"""Regression tests for boot restart-message ordering and alias persistence."""

import asyncio
from pathlib import Path
import shutil
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does).
import heroku.main  # noqa: F401
from heroku import loader as core_loader
from heroku.modules import loader as loader_module
from heroku.modules import settings as settings_module
from heroku.modules import updater as updater_module


class FakeDB:
    def __init__(self, values=None):
        self.values = dict(values or {})
        self.set_calls = []

    def get(self, owner, key, default=None):
        return self.values.get((owner, key), default)

    def set(self, owner, key, value):
        self.set_calls.append((owner, key, value))
        self.values[(owner, key)] = value


def make_modules_registry(db=None):
    """Create a real Modules instance without spawning background tasks or InlineManager."""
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
        tg_id=1,
        dispatcher=SimpleNamespace(raw_handlers=[]),
        list_event_handlers=lambda: [],
    )
    allmodules._db = db if db is not None else FakeDB()
    allmodules.db = allmodules._db
    allmodules.translator = SimpleNamespace(
        load_module_translations=AsyncMock(return_value={})
    )
    allmodules.secure_boot = False
    allmodules._ready_event = None
    allmodules.inline = SimpleNamespace(
        _reset_reverse_lookup_cache=Mock(),
        register_bot_update_handler=Mock(),
        unregister_bot_update_handler=Mock(),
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


class CallableStrings(dict):
    def __call__(self, key):
        return self[key]


class StubModule(core_loader.Module):
    def __init__(self, name, command_names=(), origin="<core>", ready_coro=None):
        self.name = name
        self.strings = CallableStrings({"name": name})
        self.__origin__ = origin
        self._ready_coro = ready_coro
        self._custom_commands = {
            cmd_name: self._stub_command for cmd_name in command_names
        }
        self.heroku_inline_handlers = {}
        self.heroku_callback_handlers = {}
        self.heroku_watchers = {}

    async def _stub_command(self, message):
        return message

    @property
    def commands(self):
        return dict(self._custom_commands)

    @property
    def heroku_commands(self):
        return dict(self._custom_commands)

    async def client_ready(self):
        if self._ready_coro is not None:
            await self._ready_coro()


def make_settings_mod(allmodules, initial_aliases=None):
    mod = object.__new__(settings_module.CoreMod)
    mod.allmodules = allmodules
    mod._store = {"aliases": dict(initial_aliases or {})}
    mod.set_calls = []
    mod.strings = {
        "name": "Settings",
        "alias_args": "alias_args",
        "no_command": "no_command:{0}",
        "alias_exists": "alias_exists:{alias}:{command}",
        "alias_created": "alias_created:{0}",
        "aliases_created": "aliases_created:{count}\n{aliases}",
        "aliases_created_line": "{aliases} -> {command}",
        "delalias_args": "delalias_args",
        "aliases_cleared": "aliases_cleared",
        "alias_removed": "alias_removed:{0}",
        "aliases_removed": "aliases_removed:{count}:{aliases}",
        "no_alias": "no_alias:{0}",
    }

    def get_val(key, default=None):
        return mod._store.get(key, default)

    def set_val(key, value):
        mod.set_calls.append((key, value))
        mod._store[key] = value

    mod.get = get_val
    mod.set = set_val
    return mod


def make_updater_mod(
    allmodules,
    db,
    *,
    msg_ref="123:456",
    restart_ts=1000.0,
    modules_count=None,
):
    mod = object.__new__(updater_module.UpdaterMod)
    mod._notified = None
    mod._last_emfile_warning = 0.0
    mod._last_git_fetch = 0.0
    mod._git_fetch_backoff_until = 0.0
    mod._restart_msg_lock = asyncio.Lock()
    mod._full_restart_done = False
    mod.poller = None
    mod.allmodules = allmodules
    mod.db = db
    mod._db = db
    mod.__origin__ = "<core>"
    mod.config = {
        "GIT_ORIGIN_URL": "https://github.com/unsidogandon/ratko",
        "GIT_BRANCH": "main",
        "disable_notifications": True,
        "autoupdate": False,
    }
    mod.strings = {
        "name": "Updater",
        "success": "SUCCESS:{0}",
        "full_success": "FULL_SUCCESS:{0}",
        "full_fail": "FULL_FAIL:{0}:{1}",
        "secure_boot_complete": "SECURE_OK:{0}",
        "secure_boot_fail": "SECURE_FAIL:{0}:{1}",
    }
    mod._store = {
        "selfupdatemsg": msg_ref,
        "restart_ts": restart_ts,
    }
    if modules_count is not None:
        db.set("Updater", "modules_count", modules_count)

    mod.get = lambda key, default=None: mod._store.get(key, default)

    def set_val(key, value):
        mod._store[key] = value

    mod.set = set_val
    mod._exteragram_text = lambda text: text
    mod._client = SimpleNamespace(
        edit_message=AsyncMock(),
        delete_messages=AsyncMock(),
    )
    mod.inline = SimpleNamespace(
        bot=SimpleNamespace(edit_message_text=AsyncMock()),
        sanitise_text=lambda text: text,
    )
    return mod


def make_loader_mod(
    allmodules,
    db,
    settings_mod,
    updater_mod=None,
    *,
    auto_update=False,
    todo=None,
    download_side_effect=None,
):
    mod = object.__new__(loader_module.LoaderMod)
    mod.fully_loaded = False
    mod._secure_boot = False
    mod._links_cache = {}
    mod._storage = None
    mod._config_autosaver = None
    mod._db = db
    mod.db = db
    mod._client = allmodules.client
    mod.allmodules = allmodules
    mod.__origin__ = "<core>"
    mod.strings = {"name": "Loader"}
    mod.config = {
        "MODULES_REPO": loader_module.DEFAULT_MODULES_REPO,
        "auto_update_modules": auto_update,
    }
    mod._todo = dict(todo or {})
    mod._download_calls = []
    mod._update_db_calls = 0

    async def fake_get_modules_to_load():
        return dict(mod._todo)

    async def fake_download_and_install(url, name=None):
        mod._download_calls.append((url, name))
        if download_side_effect is not None:
            raise download_side_effect
        return 0

    def fake_update_modules_in_db():
        mod._update_db_calls += 1

    def lookup(name):
        lowered = name.lower()
        if lowered == "settings":
            return settings_mod
        if lowered == "updater" and updater_mod is not None:
            return updater_mod
        raise AttributeError(name)

    # Plain functions (not Mock objects) so get_commands() doesn't see truthy .is_command
    mod._get_modules_to_load = fake_get_modules_to_load
    mod.download_and_install = fake_download_and_install
    mod.update_modules_in_db = fake_update_modules_in_db
    mod.lookup = lookup
    return mod


class RestartMessageOrderingTest(unittest.IsolatedAsyncioTestCase):
    async def test_restart_saves_pending_settings_on_every_account(self):
        db = FakeDB()
        registry = make_modules_registry(db)
        updater = make_updater_mod(registry, db)
        updater.strings["restarting_caption"] = "{}"
        updater.process_restart_message = AsyncMock()
        updater._client.heroku_me = SimpleNamespace(premium=False)
        updater.allclients = []
        saved = []
        for index in range(2):
            client = SimpleNamespace(loader=make_modules_registry(), disconnect=AsyncMock())
            updater.allclients.append(client)
            store = {}
            saved.append(store)
            module = SimpleNamespace(
                config=core_loader.ModuleConfig(core_loader.ConfigValue("value", "initial")),
                pointer=Mock(return_value=store),
            )
            module.config["value"] = f"account-{index}"
            client.loader.modules.append(module)
        msg = SimpleNamespace(client=updater.allclients[0])
        with patch.object(updater_module, "restart") as restart, patch.object(
            updater_module.utils, "answer", new_callable=AsyncMock
        ), patch.object(updater_module.logging, "getLogger", return_value=SimpleNamespace(handlers=[Mock()])):
            await updater.restart_common(msg)
        restart.assert_called_once()
        self.assertEqual(saved, [{"value": "account-0"}, {"value": "account-1"}])

    async def test_restart_skips_unready_modules_while_saving_ready_modules(self):
        db = FakeDB()
        registry = make_modules_registry(db)
        updater = make_updater_mod(registry, db)
        updater.strings["restarting_caption"] = "{}"
        updater.process_restart_message = AsyncMock()
        updater._client.heroku_me = SimpleNamespace(premium=False)

        client = SimpleNamespace(loader=make_modules_registry(), disconnect=AsyncMock())
        updater.allclients = [client]

        unready_store = {}
        unready_mod = SimpleNamespace(
            _ratko_ready=False,
            config=core_loader.ModuleConfig(core_loader.ConfigValue("value", "default")),
            pointer=Mock(return_value=unready_store),
        )
        unready_mod.config["value"] = "unready-default"

        ready_store = {}
        ready_mod = SimpleNamespace(
            _ratko_ready=True,
            config=core_loader.ModuleConfig(core_loader.ConfigValue("value", "initial")),
            pointer=Mock(return_value=ready_store),
        )
        ready_mod.config["value"] = "ready-updated"

        client.loader.modules.extend([unready_mod, ready_mod])
        msg = SimpleNamespace(client=client)
        with patch.object(updater_module, "restart") as restart, patch.object(
            updater_module.utils, "answer", new_callable=AsyncMock
        ), patch.object(
            updater_module.logging,
            "getLogger",
            return_value=SimpleNamespace(handlers=[Mock()]),
        ):
            await updater.restart_common(msg)

        restart.assert_called_once()
        unready_mod.pointer.assert_not_called()
        self.assertEqual(unready_store, {})
        self.assertTrue(hasattr(unready_mod.config._config["value"], "_save_marker"))
        self.assertEqual(ready_store, {"value": "ready-updated"})
        self.assertFalse(hasattr(ready_mod.config._config["value"], "_save_marker"))

    async def _run_boot_restart_race(self, *, msg_ref, is_inline):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        settings_mod = make_settings_mod(allmodules)
        updater_mod = make_updater_mod(
            allmodules,
            db,
            msg_ref=msg_ref,
            modules_count=3,
        )
        loader_mod = make_loader_mod(allmodules, db, settings_mod, updater_mod)

        edits = []
        update_edit_started = asyncio.Event()
        release_update_edit = asyncio.Event()
        slow_mod_finished = False
        full_restart_called_before_ready = False

        async def slow_edit(*args, **kwargs):
            text = kwargs["text"] if is_inline else args[2]
            if text.startswith("SUCCESS:"):
                update_edit_started.set()
                await release_update_edit.wait()
            elif not slow_mod_finished:
                nonlocal full_restart_called_before_ready
                full_restart_called_before_ready = True
            edits.append(text.split(":", 1)[0])

        if is_inline:
            updater_mod.inline.bot.edit_message_text = AsyncMock(side_effect=slow_edit)
        else:
            updater_mod._client.edit_message = AsyncMock(side_effect=slow_edit)

        async def slow_module_ready():
            nonlocal slow_mod_finished
            await update_edit_started.wait()
            await asyncio.sleep(0.01)
            release_update_edit.set()
            await asyncio.sleep(0.01)
            slow_mod_finished = True

        async def updater_ready():
            if updater_mod.get("selfupdatemsg") is not None:
                await updater_mod.update_complete()

        updater_mod.client_ready = updater_ready
        slow_mod = StubModule(
            "SlowMod",
            command_names=("slow",),
            origin="<file>",
            ready_coro=slow_module_ready,
        )
        allmodules.modules = [loader_mod, updater_mod, slow_mod]

        scheduled_tasks = []
        real_ensure_future = asyncio.ensure_future

        def track_future(coro):
            task = real_ensure_future(coro)
            scheduled_tasks.append(task)
            return task

        real_sleep = asyncio.sleep

        async def fast_sleep(delay):
            if delay >= 60:
                return
            await real_sleep(delay)

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track_future),
            patch.object(updater_module.asyncio, "sleep", side_effect=fast_sleep),
        ):
            await allmodules.send_ready()
            self.assertEqual(len(scheduled_tasks), 1)
            await asyncio.gather(*scheduled_tasks)

        self.assertFalse(full_restart_called_before_ready)
        self.assertEqual(edits, ["SUCCESS", "FULL_SUCCESS"])
        self.assertIsNone(updater_mod.get("selfupdatemsg"))
        self.assertIsNone(updater_mod.get("restart_ts"))
        self.assertTrue(loader_mod.fully_loaded)
        if not is_inline:
            updater_mod._client.delete_messages.assert_awaited_once_with(123, 456)

    async def test_send_ready_orders_regular_restart_message_edits(self):
        await self._run_boot_restart_race(msg_ref="123:456", is_inline=False)

    async def test_send_ready_orders_inline_restart_message_edits(self):
        await self._run_boot_restart_race(msg_ref="inline_token_1", is_inline=True)

    async def test_concurrent_update_complete_then_full_restart_is_serialized(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        updater_mod = make_updater_mod(allmodules, db, msg_ref="10:20", modules_count=0)

        edits = []
        entered_update = asyncio.Event()
        release_update = asyncio.Event()

        async def edit_side_effect(chat_id, msg_id, text):
            if text.startswith("SUCCESS:"):
                entered_update.set()
                await release_update.wait()
            edits.append(text.split(":", 1)[0])

        updater_mod._client.edit_message = AsyncMock(side_effect=edit_side_effect)

        real_sleep = asyncio.sleep

        async def fast_sleep(delay):
            if delay >= 60:
                return
            await real_sleep(delay)

        with patch.object(updater_module.asyncio, "sleep", side_effect=fast_sleep):
            t_update = asyncio.create_task(updater_mod.update_complete())
            await entered_update.wait()
            t_full = asyncio.create_task(updater_mod.full_restart_complete())
            await real_sleep(0)
            self.assertEqual(edits, [])
            release_update.set()
            await asyncio.gather(t_update, t_full)

        self.assertEqual(edits, ["SUCCESS", "FULL_SUCCESS"])
        updater_mod._client.delete_messages.assert_awaited_once_with(10, 20)

    async def test_update_complete_error_releases_lock_for_full_restart_complete(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        updater_mod = make_updater_mod(allmodules, db, msg_ref="10:20", modules_count=0)

        edits = []

        async def edit_side_effect(chat_id, msg_id, text):
            if text.startswith("SUCCESS:"):
                raise RuntimeError("transient edit failure")
            edits.append(text.split(":", 1)[0])

        updater_mod._client.edit_message = AsyncMock(side_effect=edit_side_effect)

        with self.assertRaises(RuntimeError):
            await updater_mod.update_complete()

        self.assertFalse(updater_mod._restart_msg_lock.locked())
        self.assertEqual(updater_mod.get("selfupdatemsg"), "10:20")

        with patch.object(updater_module.asyncio, "sleep", AsyncMock()):
            await updater_mod.full_restart_complete()

        self.assertEqual(edits, ["FULL_SUCCESS"])
        self.assertIsNone(updater_mod.get("selfupdatemsg"))
        self.assertIsNone(updater_mod.get("restart_ts"))
        updater_mod._client.delete_messages.assert_awaited_once_with(10, 20)

    async def test_update_complete_never_overwrites_after_full_restart_complete(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        updater_mod = make_updater_mod(allmodules, db, msg_ref="10:20", modules_count=0)

        edits = []

        async def edit_side_effect(chat_id, msg_id, text):
            edits.append(text.split(":", 1)[0])

        updater_mod._client.edit_message = AsyncMock(side_effect=edit_side_effect)

        with patch.object(updater_module.asyncio, "sleep", AsyncMock()):
            await updater_mod.full_restart_complete()
            await updater_mod.update_complete()

        self.assertEqual(edits, ["FULL_SUCCESS"])

    async def test_full_restart_complete_does_not_hold_lock_during_delete_sleep(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        updater_mod = make_updater_mod(allmodules, db, msg_ref="10:20", modules_count=0)

        in_sleep = asyncio.Event()
        release_sleep = asyncio.Event()
        lock_was_held_in_sleep = None

        async def controlled_sleep(delay):
            nonlocal lock_was_held_in_sleep
            if delay == 60:
                lock_was_held_in_sleep = updater_mod._restart_msg_lock.locked()
                in_sleep.set()
                await release_sleep.wait()

        with patch.object(updater_module.asyncio, "sleep", side_effect=controlled_sleep):
            task = asyncio.create_task(updater_mod.full_restart_complete())
            await in_sleep.wait()
            self.assertFalse(lock_was_held_in_sleep)
            # Concurrent update_complete must acquire the lock immediately and exit cleanly.
            await asyncio.wait_for(updater_mod.update_complete(), timeout=0.5)
            release_sleep.set()
            await task

        updater_mod._client.edit_message.assert_awaited_once()
        updater_mod._client.delete_messages.assert_awaited_once_with(10, 20)

    async def test_update_modules_still_finalizes_restart_on_download_error(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        settings_mod = make_settings_mod(allmodules)
        updater_mod = make_updater_mod(allmodules, db, msg_ref="10:20", modules_count=0)
        loader_mod = make_loader_mod(
            allmodules,
            db,
            settings_mod,
            updater_mod,
            auto_update=True,
            todo={"BrokenMod": "https://example.com/broken.py"},
            download_side_effect=RuntimeError("boom"),
        )
        allmodules.modules = [loader_mod]
        allmodules.register_external = AsyncMock(return_value=[])

        with (
            patch.object(updater_module.asyncio, "sleep", AsyncMock()),
            patch.object(loader_module.logger, "exception") as log_exc,
        ):
            await loader_mod._update_modules()

        log_exc.assert_called_once()
        self.assertTrue(loader_mod.fully_loaded)
        self.assertTrue(updater_mod._full_restart_done)
        updater_mod._client.edit_message.assert_awaited_once()

    def test_langpacks_close_bold_tag_in_full_fail(self):
        langpacks_dir = Path(core_loader.__file__).resolve().parent / "langpacks"
        checked = 0
        for path in sorted(langpacks_dir.glob("*.yml")):
            for line in path.read_text(encoding="utf-8").splitlines():
                if line.strip().startswith("full_fail:") and "<b>" in line:
                    checked += 1
                    self.assertIn(
                        "</b>\\n<i>",
                        line,
                        f"Unclosed <b> tag in {path.name}: {line}",
                    )
        self.assertGreaterEqual(checked, 10)

    def test_ascii_face_removed_from_utils(self):
        import heroku.utils
        import heroku.utils.entity

        self.assertFalse(hasattr(heroku.utils, "ascii_face"))
        self.assertFalse(hasattr(heroku.utils.entity, "ascii_face"))

    def test_langpacks_format_without_ascii_face(self):
        import string

        from heroku.translations import BaseTranslator

        langpacks_dir = Path(core_loader.__file__).resolve().parent / "langpacks"
        pack_paths = sorted(langpacks_dir.glob("*.yml"))
        self.assertEqual(len(pack_paths), 11)

        expected_specs = [
            ("updater", "success", ("7",)),
            ("updater", "full_success", ("12",)),
            ("updater", "full_fail", ("12", "3")),
            ("updater", "secure_boot_complete", ("5",)),
            ("updater", "secure_boot_fail", ("5", "2")),
            (
                "loader",
                "loaded",
                (
                    "SampleMod",
                    " v1.0",
                    "DOC",
                    "HELP",
                    "PLACEHOLDERS",
                    "DEV",
                    "DEPS",
                    "LINK",
                    "BLOB",
                    "SUB",
                ),
            ),
        ]

        formatter = string.Formatter()
        formatted_packs = 0
        for path in pack_paths:
            parsed = BaseTranslator._parse_pack(
                path.read_text(encoding="utf-8"),
                path.suffix,
            )
            for section, key, args in expected_specs:
                template = parsed[section][key]
                rendered = template.format(*args)
                self.assertNotIn(
                    " </b>",
                    template,
                    f"Trailing space before </b> in {path.name} {section}.{key}: {template!r}",
                )
                if path.name != "unsido.yml":
                    placeholders = [
                        field
                        for _, field, _, _ in formatter.parse(template)
                        if field is not None
                    ]
                    self.assertEqual(
                        len(placeholders),
                        len(args),
                        f"Placeholder count mismatch in {path.name} {section}.{key}: {template!r}",
                    )
                    for arg in args:
                        self.assertIn(arg, rendered)
            if path.name != "unsido.yml":
                formatted_packs += 1
        self.assertEqual(formatted_packs, 10)

    def test_langpacks_no_update_emoji_and_html_parsing(self):
        from herokutl.extensions import html as tl_html
        from herokutl.tl.types import MessageEntityCustomEmoji

        from heroku.inline import utils as inline_utils
        from heroku.translations import BaseTranslator
        from heroku.utils import grep as grep_utils
        from heroku.utils import messages as msg_utils
        from heroku.utils import rich as rich_utils

        expected_emoji_id = 5258200195589504369
        expected_tag = f"<tg-emoji emoji-id={expected_emoji_id}>🔄</tg-emoji>"
        quoted_tag = f'<tg-emoji emoji-id="{expected_emoji_id}">🔄</tg-emoji>'

        langpacks_dir = Path(core_loader.__file__).resolve().parent / "langpacks"
        checked = 0
        for path in sorted(langpacks_dir.glob("*.yml")):
            parsed = BaseTranslator._parse_pack(
                path.read_text(encoding="utf-8"),
                path.suffix,
            )
            no_update = parsed["updater"]["no_update"]
            self.assertNotIn("5465496001856950230", no_update)
            if path.name == "unsido.yml":
                continue

            checked += 1
            self.assertIn(
                expected_tag,
                no_update,
                f"Expected updated emoji tag in {path.name}: {no_update!r}",
            )

            plain, entities = tl_html.parse(no_update)
            self.assertTrue(plain.startswith("🔄 "), f"Unexpected parsed text in {path.name}: {plain!r}")
            custom_emojis = [
                ent for ent in entities if isinstance(ent, MessageEntityCustomEmoji)
            ]
            self.assertEqual(len(custom_emojis), 1)
            self.assertEqual(custom_emojis[0].document_id, expected_emoji_id)
            self.assertEqual(custom_emojis[0].offset, 0)

            self.assertTrue(inline_utils.TG_EMOJI_RE.search(no_update))
            match = msg_utils.TG_EMOJI_TAG_PATTERN.search(no_update)
            self.assertIsNotNone(match)
            self.assertEqual(match[1] or match[2] or match[3], str(expected_emoji_id))
            self.assertEqual(match[4], "🔄")

        self.assertEqual(checked, 10)

        # Verify unquoted and quoted <tg-emoji> forms parse identically across
        # herokutl, messages, inline, grep, and rich rendering.
        self.assertEqual(tl_html.parse(expected_tag), tl_html.parse(quoted_tag))
        self.assertEqual(
            grep_utils.filter_rich_lines(expected_tag, "", ""),
            grep_utils.filter_rich_lines(quoted_tag, "", ""),
        )
        rich_block = SimpleNamespace(
            blocks=[
                type(
                    "PageBlockParagraph",
                    (),
                    {
                        "text": type(
                            "TextCustomEmoji",
                            (),
                            {"document_id": expected_emoji_id, "alt": "🔄"},
                        )()
                    },
                )()
            ]
        )
        rendered_rich = rich_utils.rich_message_to_html(rich_block)
        self.assertEqual(rendered_rich, expected_tag)
        self.assertEqual(tl_html.parse(rendered_rich), tl_html.parse(quoted_tag))


class AliasPersistenceAndSafetyTest(unittest.IsolatedAsyncioTestCase):
    async def test_slow_module_aliases_survive_boot_and_db_is_not_wiped(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        initial_aliases = {
            "sl": "SlowCmd arg1",
            "missing": "MissingModCmd -x",
            "empty": "   ",
        }
        settings_mod = make_settings_mod(allmodules, initial_aliases=initial_aliases)
        loader_mod = make_loader_mod(allmodules, db, settings_mod)

        loader_done = asyncio.Event()
        release_slow = asyncio.Event()

        async def slow_ready():
            await release_slow.wait()

        slow_mod = StubModule(
            "SlowMod",
            command_names=("slowcmd",),
            origin="<file>",
            ready_coro=slow_ready,
        )
        allmodules.modules = [loader_mod, slow_mod]

        scheduled_tasks = []
        real_ensure_future = asyncio.ensure_future

        def track_future(coro):
            task = real_ensure_future(coro)
            scheduled_tasks.append(task)
            loader_done.set()
            return task

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track_future),
        ):
            send_ready_task = asyncio.create_task(allmodules.send_ready())
            await asyncio.wait_for(loader_done.wait(), timeout=2.0)
            # Yield to let _update_modules() start and block on _ready_event.
            await asyncio.sleep(0.01)
            self.assertFalse(loader_mod.fully_loaded)
            release_slow.set()
            await send_ready_task
            await asyncio.gather(*scheduled_tasks)

        self.assertTrue(loader_mod.fully_loaded)
        # Slow module's alias is active in memory; unloaded module's alias is not active.
        self.assertEqual(allmodules.aliases, {"sl": "slowcmd arg1"})
        # DB aliases were never overwritten/wiped!
        self.assertEqual(settings_mod.set_calls, [])
        self.assertEqual(settings_mod.get("aliases"), initial_aliases)

        # Loading the previously missing module later via load_module restores its alias cleanly
        # (and safely skips empty/blank DB alias entries).
        missing_mod = StubModule(
            "MissingMod",
            command_names=("missingmodcmd",),
            origin="<file>",
        )

        async def fake_register_module(*args, **kwargs):
            allmodules.modules.append(missing_mod)
            return missing_mod

        allmodules.register_module = AsyncMock(side_effect=fake_register_module)
        allmodules.send_config_one = Mock()
        loaded_ok = await loader_mod.load_module(
            "class MissingMod: pass\n",
            message=None,
            origin="<string>",
            save_fs=False,
        )
        self.assertTrue(loaded_ok)
        self.assertEqual(allmodules.aliases["missing"], "missingmodcmd -x")

    async def test_secure_boot_keeps_only_active_aliases_in_memory_and_preserves_db(self):
        db = FakeDB({("heroku.loader", "secure_boot"): True})
        allmodules = make_modules_registry(db)
        core_mod = StubModule("CoreStub", command_names=("ping",), origin="<core>")
        allmodules.register_commands(core_mod)

        initial_aliases = {
            "p": "Ping",
            "ext": "ExternalCmd arg",
        }
        settings_mod = make_settings_mod(allmodules, initial_aliases=initial_aliases)
        loader_mod = make_loader_mod(allmodules, db, settings_mod, auto_update=True)
        allmodules.modules = [core_mod, loader_mod]

        # Simulate LoaderMod.client_ready() pre-populating all stored aliases before _update_modules()
        allmodules.add_aliases(initial_aliases)
        self.assertIn("ext", allmodules.aliases)

        await loader_mod._update_modules()

        self.assertTrue(loader_mod._secure_boot)
        self.assertTrue(loader_mod.fully_loaded)
        self.assertEqual(allmodules.aliases, {"p": "ping"})
        self.assertEqual(settings_mod.set_calls, [])
        self.assertEqual(settings_mod.get("aliases"), initial_aliases)

    async def test_reload_core_waits_for_all_core_modules_before_update_modules(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        settings_mod = make_settings_mod(allmodules, initial_aliases={"p": "ping"})
        old_loader = make_loader_mod(allmodules, db, settings_mod)
        new_loader = make_loader_mod(allmodules, db, settings_mod)
        allmodules.modules = [old_loader]

        late_ready_started = asyncio.Event()
        release_late = asyncio.Event()
        late_core_mod = StubModule(
            "LateCoreMod",
            command_names=("ping",),
            origin="<core>",
            ready_coro=lambda: self._wait_and_signal(late_ready_started, release_late),
        )

        async def fake_register_all(no_external=False):
            allmodules.modules = [new_loader, late_core_mod]
            return [new_loader, late_core_mod]

        allmodules.register_all = AsyncMock(side_effect=fake_register_all)
        allmodules.send_config_one = Mock()

        scheduled_tasks = []
        real_ensure_future = asyncio.ensure_future

        def track_future(coro):
            task = real_ensure_future(coro)
            scheduled_tasks.append(task)
            return task

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track_future),
        ):
            reload_task = asyncio.create_task(old_loader.reload_core())
            await asyncio.wait_for(late_ready_started.wait(), timeout=2.0)
            await asyncio.sleep(0.01)
            # new_loader's _update_modules() must still be waiting for late_core_mod.
            self.assertFalse(new_loader.fully_loaded)
            release_late.set()
            count = await reload_task
            await asyncio.gather(*scheduled_tasks)

        self.assertEqual(count, 2)
        self.assertTrue(new_loader.fully_loaded)
        self.assertEqual(allmodules.aliases, {"p": "ping"})
        self.assertEqual(settings_mod.get("aliases"), {"p": "ping"})

    @staticmethod
    async def _wait_and_signal(started: asyncio.Event, release: asyncio.Event):
        started.set()
        await release.wait()

    def test_alias_helpers_normalization_and_empty_command_safety(self):
        allmodules = make_modules_registry()
        mod = StubModule("Dummy", command_names=("ping",), origin="<file>")
        allmodules.register_commands(mod)

        # Case-insensitive add_alias and empty input rejection
        self.assertTrue(allmodules.add_alias("  MyPing ", "Ping", "--fast"))
        self.assertEqual(allmodules.aliases["myping"], "ping --fast")
        self.assertFalse(allmodules.add_alias("   ", "ping"))
        self.assertFalse(allmodules.add_alias("emptycmd", "   "))
        self.assertFalse(allmodules.add_alias("unknown", "nope"))

        # Case-insensitive find_alias with include_legacy=True
        self.assertEqual(
            allmodules.find_alias("MYPING", include_legacy=True),
            "ping --fast",
        )

        # add_aliases ignores empty/non-string entries and normalizes valid ones
        allmodules.add_aliases(
            {
                "Empty": "",
                "Spaces": "   ",
                "": "ping",
                "BadType": None,
                "Upper": "Ping 123",
            }
        )
        self.assertNotIn("empty", allmodules.aliases)
        self.assertNotIn("spaces", allmodules.aliases)
        self.assertNotIn("", allmodules.aliases)
        self.assertEqual(allmodules.aliases["upper"], "ping 123")

        # Corrupted empty strings in self.aliases do not crash register/unregister/dispatch
        allmodules.aliases["corrupt"] = "   "
        allmodules.register_commands(mod)
        self.assertEqual(allmodules.dispatch_candidates("corrupt")[1], [])
        allmodules.unregister_commands(mod, purpose="unload")
        self.assertNotIn("myping", allmodules.aliases)
        self.assertNotIn("upper", allmodules.aliases)

    async def test_addalias_multiline_atomicity_and_case_normalization(self):
        allmodules = make_modules_registry()
        allmodules.commands = {"ping": Mock(), "help": Mock()}
        settings_mod = make_settings_mod(allmodules)
        answers = []

        async def fake_answer(message, text):
            answers.append(text)

        # Line 2 has unknown command -> line 1 must NOT leak into memory or DB
        msg_bad = ".addalias a1 Ping\na2 unknowncmd"
        with patch.object(settings_module.utils, "answer", side_effect=fake_answer):
            await settings_mod.addalias(msg_bad)

        self.assertEqual(allmodules.aliases, {})
        self.assertEqual(settings_mod.get("aliases"), {})
        self.assertEqual(settings_mod.set_calls, [])
        self.assertEqual(answers[-1], "no_command:unknowncmd")

        # Simulated add_alias failure on item 2 -> item 1 rolled back from memory and DB untouched
        real_add_alias = allmodules.add_alias
        call_count = 0

        def fail_second(alias, cmd, rest=None):
            nonlocal call_count
            call_count += 1
            if call_count == 2:
                return False
            return real_add_alias(alias, cmd, rest)

        allmodules.add_alias = fail_second
        msg_partial = ".addalias a1 Ping\na2 Help"
        with patch.object(settings_module.utils, "answer", side_effect=fake_answer):
            await settings_mod.addalias(msg_partial)

        self.assertEqual(allmodules.aliases, {})
        self.assertEqual(settings_mod.get("aliases"), {})
        self.assertEqual(settings_mod.set_calls, [])

        # Valid multi-line batch (with mixed-case command and duplicate alias) persists cleanly
        allmodules.add_alias = real_add_alias
        msg_ok = ".addalias A1 Ping -v\na2, A1 Help"
        with patch.object(settings_module.utils, "answer", side_effect=fake_answer):
            await settings_mod.addalias(msg_ok)

        self.assertEqual(allmodules.aliases, {"a1": "ping -v", "a2": "help"})
        self.assertEqual(
            settings_mod.get("aliases"),
            {"a1": "ping -v", "a2": "help"},
        )
        self.assertEqual(len(settings_mod.set_calls), 1)

    async def test_delalias_removes_legacy_case_and_unloaded_db_keys(self):
        allmodules = make_modules_registry()
        allmodules.commands = {"ping": Mock()}
        allmodules.add_alias("legacy", "ping")
        settings_mod = make_settings_mod(
            allmodules,
            initial_aliases={
                "Legacy": "Ping",
                "OfflineAlias": "offlinecmd",
                "keep": "ping",
            },
        )
        answers = []

        async def fake_answer(message, text):
            answers.append(text)

        msg = ".delalias LEGACY, offlinealias"
        with patch.object(settings_module.utils, "answer", side_effect=fake_answer):
            await settings_mod.delalias(msg)

        self.assertNotIn("legacy", allmodules.aliases)
        self.assertEqual(settings_mod.get("aliases"), {"keep": "ping"})
        self.assertIn("aliases_removed:2:legacy, offlinealias", answers[-1])


class TwoStageBootEndToEndTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="ratko-two-stage-e2e-")
        self.addCleanup(shutil.rmtree, self.tmpdir, True)

    def _cleanup_modules(self, allmodules):
        for mod in list(getattr(allmodules, "modules", ())):
            py_mod = getattr(mod, "__python_module__", None)
            if py_mod is not None:
                sys.modules.pop(py_mod.__name__, None)

    async def test_two_stage_boot_core_first_message1_then_external_message2_without_rerunning_core(self):
        core_dir = Path(self.tmpdir) / "modules"
        loaded_dir = Path(self.tmpdir) / "loaded_modules"
        core_dir.mkdir()
        loaded_dir.mkdir()

        (core_dir / "core_sample.py").write_text(
            "from heroku import loader\n"
            "class CoreSampleMod(loader.Module):\n"
            "    strings = {'name': 'CoreSample'}\n"
            "    def __init__(self):\n"
            "        self.config_calls = 0\n"
            "        self.ready_calls = 0\n"
            "    def config_complete(self):\n"
            "        self.config_calls += 1\n"
            "    async def client_ready(self):\n"
            "        self.ready_calls += 1\n"
            "    @loader.command()\n"
            "    async def coreping(self, message):\n"
            "        return 'core-pong'\n",
            encoding="utf-8",
        )
        (loaded_dir / "ExtAlphaMod_77.py").write_text(
            "from heroku import loader\n"
            "class ExtAlphaMod(loader.Module):\n"
            "    strings = {'name': 'ExtAlpha'}\n"
            "    def __init__(self):\n"
            "        self.config_calls = 0\n"
            "        self.ready_calls = 0\n"
            "    def config_complete(self):\n"
            "        self.config_calls += 1\n"
            "    async def client_ready(self):\n"
            "        self.ready_calls += 1\n"
            "    @loader.command()\n"
            "    async def extalpha(self, message):\n"
            "        return 'alpha-ok'\n",
            encoding="utf-8",
        )
        (loaded_dir / "ExtBetaMod_77.py").write_text(
            "from heroku import loader\n"
            "class ExtBetaMod(loader.Module):\n"
            "    strings = {'name': 'ExtBeta'}\n"
            "    def __init__(self):\n"
            "        self.config_calls = 0\n"
            "        self.ready_calls = 0\n"
            "    def config_complete(self):\n"
            "        self.config_calls += 1\n"
            "    async def client_ready(self):\n"
            "        self.ready_calls += 1\n"
            "    @loader.command()\n"
            "    async def extbeta(self, message):\n"
            "        return 'beta-ok'\n",
            encoding="utf-8",
        )

        alpha_url = "https://example.com/ext_alpha.py"
        db = FakeDB({("LoaderMod", "loaded_modules"): {"ExtAlphaMod": alpha_url}})
        allmodules = make_modules_registry(db)
        allmodules.client.tg_id = 77
        allmodules.translator = SimpleNamespace(
            load_module_translations=AsyncMock(return_value={}),
            getkey=lambda key: False,
            db=db,
        )
        settings_mod = make_settings_mod(
            allmodules,
            initial_aliases={
                "cp": "CorePing",
                "ea": "ExtAlpha --fast",
                "missing": "NoSuchCmd",
            },
        )
        # 5 total modules expected across core + external:
        # CoreSampleMod, LoaderMod, UpdaterMod, ExtAlphaMod, ExtBetaMod
        updater_mod = make_updater_mod(
            allmodules,
            db,
            msg_ref="123:456",
            modules_count=5,
        )
        updater_mod.config = core_loader.ModuleConfig(
            core_loader.ConfigValue("GIT_ORIGIN_URL", "https://github.com/unsidogandon/ratko"),
            core_loader.ConfigValue("GIT_BRANCH", "main"),
            core_loader.ConfigValue("disable_notifications", True),
            core_loader.ConfigValue("autoupdate", False),
        )
        loader_mod = make_loader_mod(allmodules, db, settings_mod, updater_mod)
        loader_mod.config = core_loader.ModuleConfig(
            core_loader.ConfigValue("MODULES_REPO", loader_module.DEFAULT_MODULES_REPO),
            core_loader.ConfigValue("auto_update_modules", False),
        )

        edits = []
        modules_at_msg1 = None
        modules_at_msg2 = None

        async def record_edit(chat_id, msg_id, text):
            nonlocal modules_at_msg1, modules_at_msg2
            tag = text.split(":", 1)[0]
            edits.append(tag)
            snapshot = [m.__class__.__name__ for m in allmodules.modules]
            if tag == "SUCCESS":
                modules_at_msg1 = snapshot
            else:
                modules_at_msg2 = snapshot

        updater_mod._client.edit_message = AsyncMock(side_effect=record_edit)

        async def updater_ready():
            if updater_mod.get("selfupdatemsg") is not None:
                await updater_mod.update_complete()

        updater_mod.client_ready = updater_ready

        scheduled_tasks = []
        real_ensure_future = asyncio.ensure_future

        def track_future(coro):
            task = real_ensure_future(coro)
            scheduled_tasks.append(task)
            return task

        with (
            patch.object(core_loader.utils, "get_base_dir", return_value=self.tmpdir),
            patch.object(core_loader, "LOADED_MODULES_DIR", str(loaded_dir)),
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track_future),
            patch.object(updater_module.asyncio, "sleep", AsyncMock()),
        ):
            # --- Stage 1: Core-only boot ---
            core_loaded = await allmodules.register_all(None, no_external=True)
            self.addCleanup(self._cleanup_modules, allmodules)
            self.assertEqual([m.__class__.__name__ for m in core_loaded], ["CoreSampleMod"])
            core_sample = core_loaded[0]

            # Add LoaderMod & UpdaterMod alongside core_sample (as core modules)
            allmodules.modules.extend([loader_mod, updater_mod])
            allmodules.send_config()
            self.assertEqual(core_sample.config_calls, 1)

            await allmodules.send_ready()
            self.assertEqual(core_sample.ready_calls, 1)
            # Message #1 fired BEFORE external modules are loaded!
            self.assertEqual(edits, ["SUCCESS"])
            self.assertEqual(
                modules_at_msg1,
                ["CoreSampleMod", "LoaderMod", "UpdaterMod"],
            )
            self.assertNotIn("extalpha", allmodules.commands)
            self.assertNotIn("extbeta", allmodules.commands)

            # --- Stage 2: Background external module load + Message #2 ---
            self.assertEqual(len(scheduled_tasks), 1)
            await asyncio.gather(*scheduled_tasks)

        # Core module was NOT re-configured or re-readied in Stage 2!
        self.assertEqual(core_sample.config_calls, 1)
        self.assertEqual(core_sample.ready_calls, 1)

        # External modules loaded, configured once, readied once, URL origin restored
        ext_alpha = next(m for m in allmodules.modules if m.__class__.__name__ == "ExtAlphaMod")
        ext_beta = next(m for m in allmodules.modules if m.__class__.__name__ == "ExtBetaMod")
        self.assertEqual(ext_alpha.config_calls, 1)
        self.assertEqual(ext_alpha.ready_calls, 1)
        self.assertEqual(ext_alpha.__origin__, alpha_url)
        self.assertEqual(ext_beta.config_calls, 1)
        self.assertEqual(ext_beta.ready_calls, 1)
        self.assertEqual(ext_beta.__origin__, "<file>")

        # Both core and external commands and aliases work; missing alias pruned from memory only
        self.assertEqual(await allmodules.commands["coreping"](None), "core-pong")
        self.assertEqual(await allmodules.commands["extalpha"](None), "alpha-ok")
        self.assertEqual(await allmodules.commands["extbeta"](None), "beta-ok")
        self.assertEqual(
            allmodules.aliases,
            {"cp": "coreping", "ea": "extalpha --fast"},
        )
        self.assertEqual(settings_mod.set_calls, [])

        # Message #2 saw all 5 modules (3 core + 2 external) -> FULL_SUCCESS!
        self.assertEqual(edits, ["SUCCESS", "FULL_SUCCESS"])
        self.assertEqual(len(modules_at_msg2), 5)
        self.assertIn("ExtAlphaMod", modules_at_msg2)
        self.assertIn("ExtBetaMod", modules_at_msg2)
        self.assertTrue(loader_mod.fully_loaded)


class MainStartupOptimizationTest(unittest.IsolatedAsyncioTestCase):
    @staticmethod
    def _make_heroku_stub():
        app = object.__new__(heroku.main.Heroku)
        app.omit_log = False
        app.clients = heroku.main.SuperList()
        app.startup_live = SimpleNamespace(
            stage=Mock(),
            finalize=Mock(),
            stop=Mock(),
        )
        app._startup_live_claimed = True
        return app

    @staticmethod
    def _make_fake_client(*, connected=True, me_values=None):
        state = {"connected": connected}
        me_iter = iter(me_values) if me_values is not None else None
        default_me = SimpleNamespace(id=42, phone="12345", premium=False)

        async def fake_get_me():
            if me_iter is not None:
                return next(me_iter)
            return default_me

        async def fake_start():
            state["connected"] = True
            return client

        client = SimpleNamespace(
            session=object(),
            is_connected=lambda: state["connected"],
            get_me=AsyncMock(side_effect=fake_get_me),
            start=AsyncMock(side_effect=fake_start),
            disconnect=AsyncMock(),
            run_until_disconnected=AsyncMock(),
            add_event_handler=Mock(),
            _state=state,
        )
        return client, default_me

    async def test_amain_wrapper_and_amain_perform_single_get_me_and_always_disconnect(self):
        app = self._make_heroku_stub()
        client, me = self._make_fake_client(connected=True)

        fake_db = SimpleNamespace(
            init=AsyncMock(),
            ensure_content_channel=AsyncMock(),
        )
        fake_translator = SimpleNamespace(init=AsyncMock())
        fake_inline = SimpleNamespace(register_manager=AsyncMock())
        fake_modules = SimpleNamespace(
            inline=fake_inline,
            register_all=AsyncMock(return_value=[]),
            send_config=Mock(),
            send_ready=AsyncMock(),
            startup_progress=None,
        )

        with (
            patch.object(heroku.main.StringSession, "save", return_value="sess-str"),
            patch.object(heroku.main, "register_secret"),
            patch.object(heroku.main.database, "Database", return_value=fake_db),
            patch.object(heroku.main, "Translator", return_value=fake_translator),
            patch.object(heroku.main.loader, "Modules", return_value=fake_modules),
            patch.object(heroku.main, "CommandDispatcher", return_value=SimpleNamespace(
                check_security=Mock(),
                handle_incoming=AsyncMock(),
                handle_command=AsyncMock(),
                handle_raw=AsyncMock(),
            )),
            patch.object(app, "_badge", AsyncMock()),
        ):
            await app.amain_wrapper(client)

        # Exactly ONE get_me() RPC across amain_wrapper + amain (not 3!), zero start() calls!
        client.get_me.assert_awaited_once()
        client.start.assert_not_awaited()
        self.assertEqual(client._tg_id, me.id)
        self.assertEqual(client.tg_id, me.id)
        self.assertEqual(client.id, me.id)
        self.assertIs(client.heroku_me, me)
        self.assertIs(client.hikka_me, me)
        client.disconnect.assert_awaited_once()

    async def test_amain_wrapper_fallback_to_start_and_disconnect_guaranteed_on_error(self):
        # 1. Connected client whose get_me() returns None -> falls back to start() and refetches get_me()
        app1 = self._make_heroku_stub()
        me1 = SimpleNamespace(id=101, phone="999", premium=False)
        client1, _ = self._make_fake_client(connected=True, me_values=[None, me1])
        amain1 = AsyncMock(return_value=False)

        with (
            patch.object(heroku.main.StringSession, "save", return_value="s1"),
            patch.object(heroku.main, "register_secret"),
            patch.object(app1, "amain", amain1),
        ):
            await app1.amain_wrapper(client1)

        client1.start.assert_awaited_once()
        self.assertEqual(client1.get_me.await_count, 2)
        self.assertEqual(client1.tg_id, 101)
        client1.disconnect.assert_awaited_once()

        # 2. Disconnected client -> falls back to start() then fetches get_me()
        app2 = self._make_heroku_stub()
        me2 = SimpleNamespace(id=202, phone="888", premium=False)
        client2, _ = self._make_fake_client(connected=False, me_values=[me2])
        amain2 = AsyncMock(return_value=False)

        with (
            patch.object(heroku.main.StringSession, "save", return_value="s2"),
            patch.object(heroku.main, "register_secret"),
            patch.object(app2, "amain", amain2),
        ):
            await app2.amain_wrapper(client2)

        client2.start.assert_awaited_once()
        client2.get_me.assert_awaited_once()
        self.assertEqual(client2.tg_id, 202)
        client2.disconnect.assert_awaited_once()

        # 3. Exception inside amain() -> disconnect() STILL runs in finally:
        app3 = self._make_heroku_stub()
        client3, _ = self._make_fake_client(connected=True)

        with (
            patch.object(heroku.main.StringSession, "save", return_value="s3"),
            patch.object(heroku.main, "register_secret"),
            patch.object(app3, "amain", AsyncMock(side_effect=RuntimeError("amain boom"))),
        ):
            with self.assertRaisesRegex(RuntimeError, "amain boom"):
                await app3.amain_wrapper(client3)

        client3.disconnect.assert_awaited_once()

    async def test_amain_overlaps_inline_with_core_load_before_content_channel_and_nonblocking_badge(self):
        app = self._make_heroku_stub()
        client, me = self._make_fake_client(connected=True)
        client.heroku_me = me
        client.tg_id = me.id

        order = []
        inline_started = asyncio.Event()
        allow_inline_finish = asyncio.Event()
        badge_started = asyncio.Event()
        badge_cancelled = asyncio.Event()

        async def fake_register_manager():
            order.append("inline_start")
            inline_started.set()
            await allow_inline_finish.wait()
            order.append("inline_done")

        async def fake_register_all(mods=None, no_external=False):
            self.assertIsNone(mods)
            self.assertTrue(no_external)
            # Waiting on inline_started proves register_manager() runs CONCURRENTLY with register_all!
            await asyncio.wait_for(inline_started.wait(), timeout=2.0)
            order.append("register_all_core")
            return []

        def fake_send_config():
            order.append("send_config")
            allow_inline_finish.set()

        async def fake_ensure_content_channel():
            # inline.register_manager() MUST have completed before ensure_content_channel!
            self.assertIn("inline_done", order)
            order.append("ensure_content_channel")

        async def fake_send_ready():
            order.append("send_ready")

        async def slow_badge(_client):
            badge_started.set()
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                badge_cancelled.set()
                raise

        async def fake_run_until_disconnected():
            # Let the non-blocking badge task start while we are already in run_until_disconnected()
            await asyncio.wait_for(badge_started.wait(), timeout=2.0)
            order.append("running")

        client.run_until_disconnected = AsyncMock(side_effect=fake_run_until_disconnected)

        fake_db = SimpleNamespace(
            init=AsyncMock(),
            ensure_content_channel=AsyncMock(side_effect=fake_ensure_content_channel),
        )
        fake_translator = SimpleNamespace(init=AsyncMock())
        fake_modules = SimpleNamespace(
            inline=SimpleNamespace(register_manager=fake_register_manager),
            register_all=AsyncMock(side_effect=fake_register_all),
            send_config=Mock(side_effect=fake_send_config),
            send_ready=AsyncMock(side_effect=fake_send_ready),
            startup_progress=None,
        )

        with (
            patch.object(heroku.main.database, "Database", return_value=fake_db),
            patch.object(heroku.main, "Translator", return_value=fake_translator),
            patch.object(heroku.main.loader, "Modules", return_value=fake_modules),
            patch.object(heroku.main, "CommandDispatcher", return_value=SimpleNamespace(
                check_security=Mock(),
                handle_incoming=AsyncMock(),
                handle_command=AsyncMock(),
                handle_raw=AsyncMock(),
            )),
            patch.object(app, "_badge", side_effect=slow_badge),
        ):
            await app.amain(True, client)

        self.assertEqual(
            order,
            [
                "inline_start",
                "register_all_core",
                "send_config",
                "inline_done",
                "ensure_content_channel",
                "send_ready",
                "running",
            ],
        )
        # Badge ran non-blockingly AND was cleanly cancelled & awaited on shutdown
        self.assertTrue(badge_cancelled.is_set())

    async def test_amain_cancels_and_stops_inline_when_core_stage_fails(self):
        for fail_step, inline_already_done in (
            ("register_all", False),
            ("send_config", False),
            ("register_all", True),
            ("send_config", True),
        ):
            with self.subTest(
                fail_step=fail_step, inline_already_done=inline_already_done
            ):
                app = self._make_heroku_stub()
                client, me = self._make_fake_client(connected=True)
                client.heroku_me = me
                client.tg_id = me.id

                inline_started = asyncio.Event()
                inline_cancelled = asyncio.Event()
                captured_task = []
                stop_mock = AsyncMock()

                async def fake_register_manager():
                    captured_task.append(asyncio.current_task())
                    inline_started.set()
                    if inline_already_done:
                        return True
                    try:
                        await asyncio.Event().wait()
                    except asyncio.CancelledError:
                        inline_cancelled.set()
                        raise

                async def fake_register_all(mods=None, no_external=False):
                    await asyncio.wait_for(inline_started.wait(), timeout=2.0)
                    if inline_already_done:
                        await asyncio.sleep(0)
                    if fail_step == "register_all":
                        raise RuntimeError("register_all boom")
                    return []

                def fake_send_config():
                    if fail_step == "send_config":
                        raise RuntimeError("send_config boom")

                fake_db = SimpleNamespace(
                    init=AsyncMock(),
                    ensure_content_channel=AsyncMock(),
                )
                fake_translator = SimpleNamespace(init=AsyncMock())
                fake_modules = SimpleNamespace(
                    inline=SimpleNamespace(
                        register_manager=fake_register_manager,
                        _stop=stop_mock,
                    ),
                    register_all=AsyncMock(side_effect=fake_register_all),
                    send_config=Mock(side_effect=fake_send_config),
                    send_ready=AsyncMock(),
                    startup_progress=None,
                )

                with (
                    patch.object(heroku.main.database, "Database", return_value=fake_db),
                    patch.object(heroku.main, "Translator", return_value=fake_translator),
                    patch.object(heroku.main.loader, "Modules", return_value=fake_modules),
                    patch.object(heroku.main, "CommandDispatcher", return_value=SimpleNamespace(
                        check_security=Mock(),
                        handle_incoming=AsyncMock(),
                        handle_command=AsyncMock(),
                        handle_raw=AsyncMock(),
                    )),
                ):
                    with self.assertRaisesRegex(RuntimeError, f"{fail_step} boom"):
                        await app.amain(True, client)

                # inline_task finished/cancelled AND modules.inline._stop() ALWAYS ran!
                self.assertEqual(len(captured_task), 1)
                self.assertTrue(captured_task[0].done())
                if not inline_already_done:
                    self.assertTrue(inline_cancelled.is_set())
                stop_mock.assert_awaited_once()
                fake_db.ensure_content_channel.assert_not_awaited()

    async def test_amain_does_not_leak_badge_task_if_progress_finalize_raises(self):
        app = self._make_heroku_stub()
        app._startup_live_claimed = False
        app.startup_live = SimpleNamespace(
            stage=Mock(),
            finalize=Mock(side_effect=RuntimeError("tty finalize boom")),
            stop=Mock(),
        )
        client, me = self._make_fake_client(connected=True)
        client.heroku_me = me
        client.tg_id = me.id

        badge_mock = AsyncMock()
        fake_db = SimpleNamespace(
            init=AsyncMock(),
            ensure_content_channel=AsyncMock(),
        )
        fake_translator = SimpleNamespace(init=AsyncMock())
        fake_modules = SimpleNamespace(
            inline=SimpleNamespace(register_manager=AsyncMock(), _stop=AsyncMock()),
            register_all=AsyncMock(return_value=[]),
            send_config=Mock(),
            send_ready=AsyncMock(),
            startup_progress=None,
        )

        with (
            patch.object(heroku.main.database, "Database", return_value=fake_db),
            patch.object(heroku.main, "Translator", return_value=fake_translator),
            patch.object(heroku.main.loader, "Modules", return_value=fake_modules),
            patch.object(heroku.main, "CommandDispatcher", return_value=SimpleNamespace(
                check_security=Mock(),
                handle_incoming=AsyncMock(),
                handle_command=AsyncMock(),
                handle_raw=AsyncMock(),
            )),
            patch.object(app, "_badge", badge_mock),
        ):
            with self.assertRaisesRegex(RuntimeError, "tty finalize boom"):
                await app.amain(True, client)

        badge_mock.assert_not_called()

    async def test_badge_offloads_git_repo_to_run_sync(self):
        app = self._make_heroku_stub()
        client = SimpleNamespace(
            tg_id=42,
            heroku_me=SimpleNamespace(premium=False),
            heroku_db=SimpleNamespace(get=lambda *a, **kw: "."),
            heroku_inline=SimpleNamespace(
                bot=SimpleNamespace(send_photo=AsyncMock())
            ),
        )
        run_sync_mock = AsyncMock(return_value=("abcdef1234567", "Up-to-date"))

        with (
            patch.object(heroku.main.version, "NO_GIT", False),
            patch.object(heroku.main.utils, "run_sync", run_sync_mock),
        ):
            await app._badge(client)

        run_sync_mock.assert_awaited_once()
        self.assertTrue(callable(run_sync_mock.await_args.args[0]))

    async def test_notify_writes_blocked_sends_warning_swallows_errors_and_noops_when_unblocked(self):
        app = self._make_heroku_stub()
        client = SimpleNamespace(send_message=AsyncMock())

        # 1. No-op when _writes_blocked is False
        clean_db = SimpleNamespace(
            _writes_blocked=False,
            get=lambda *a, **kw: ".",
        )
        await app._notify_writes_blocked(client, clean_db, None)
        client.send_message.assert_not_awaited()

        # 2. Sends HTML warning to "me" with backup filename ONLY (not full path) & custom prefix
        blocked_db = SimpleNamespace(
            _writes_blocked=True,
            _write_block_reason="corrupt SQLite database",
            _corrupt_backup_path=Path("/secret/dir/config-42.db.corrupt-20261231-120000"),
            get=lambda owner, key, default=None: "!" if key == "command_prefix" else default,
        )
        en_pack = heroku.main.Translator(client, blocked_db)._get_pack_content(
            Path("heroku/langpacks/en.yml")
        )
        en_translator = SimpleNamespace(getkey=lambda k: en_pack.get(k, False))
        await app._notify_writes_blocked(client, blocked_db, en_translator)
        client.send_message.assert_awaited_once()
        target, text = client.send_message.await_args.args
        self.assertEqual(target, "me")
        self.assertEqual(client.send_message.await_args.kwargs.get("parse_mode"), "HTML")
        self.assertIn("corrupt SQLite database", text)
        self.assertIn("config-42.db.corrupt-20261231-120000", text)
        self.assertNotIn("/secret/dir", text)
        self.assertIn("!restoredb", text)
        self.assertIn("!restoreall", text)

        # 3. Localized ru.yml template works cleanly
        client.send_message.reset_mock()
        ru_pack = heroku.main.Translator(client, blocked_db)._get_pack_content(
            Path("heroku/langpacks/ru.yml")
        )
        ru_translator = SimpleNamespace(getkey=lambda k: ru_pack.get(k, False))
        await app._notify_writes_blocked(client, blocked_db, ru_translator)
        client.send_message.assert_awaited_once()
        ru_text = client.send_message.await_args.args[1]
        self.assertIn("Не удалось загрузить базу данных", ru_text)
        self.assertIn("config-42.db.corrupt-20261231-120000", ru_text)
        self.assertIn("!restoredb", ru_text)

        # 4. Fallback English message when translator is None and no backup path
        client.send_message.reset_mock()
        redis_blocked_db = SimpleNamespace(
            _writes_blocked=True,
            _write_block_reason="Redis read/validation failed",
            _corrupt_backup_path=None,
            get=lambda *a, **kw: None,
        )
        await app._notify_writes_blocked(client, redis_blocked_db, None)
        client.send_message.assert_awaited_once()
        fb_text = client.send_message.await_args.args[1]
        self.assertIn("Redis read/validation failed", fb_text)
        self.assertIn(".restoredb", fb_text)
        self.assertNotIn("Corrupt copy", fb_text)

        # 5. Swallows send_message errors without crashing boot
        failing_client = SimpleNamespace(
            send_message=AsyncMock(side_effect=RuntimeError("network down"))
        )
        with patch.object(heroku.main.logging, "warning") as warn_mock:
            await app._notify_writes_blocked(failing_client, blocked_db, en_translator)
        warn_mock.assert_called_once()

    async def test_amain_schedules_and_cleans_up_writes_blocked_notification(self):
        app = self._make_heroku_stub()
        client, me = self._make_fake_client(connected=True)
        client.heroku_me = me
        client.tg_id = me.id
        client.send_message = AsyncMock()

        notify_started = asyncio.Event()
        notify_cancelled = asyncio.Event()

        async def slow_notify(_client, _db, _tr):
            notify_started.set()
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                notify_cancelled.set()
                raise

        async def fake_run():
            await asyncio.wait_for(notify_started.wait(), timeout=2.0)

        client.run_until_disconnected = AsyncMock(side_effect=fake_run)

        fake_db = SimpleNamespace(
            init=AsyncMock(),
            ensure_content_channel=AsyncMock(),
            _writes_blocked=True,
            _write_block_reason="corrupt SQLite database",
            _corrupt_backup_path=None,
        )
        fake_translator = SimpleNamespace(init=AsyncMock())
        fake_modules = SimpleNamespace(
            inline=SimpleNamespace(register_manager=AsyncMock()),
            register_all=AsyncMock(return_value=[]),
            send_config=Mock(),
            send_ready=AsyncMock(),
            startup_progress=None,
        )

        with (
            patch.object(heroku.main.database, "Database", return_value=fake_db),
            patch.object(heroku.main, "Translator", return_value=fake_translator),
            patch.object(heroku.main.loader, "Modules", return_value=fake_modules),
            patch.object(
                heroku.main,
                "CommandDispatcher",
                return_value=SimpleNamespace(
                    check_security=Mock(),
                    handle_incoming=AsyncMock(),
                    handle_command=AsyncMock(),
                    handle_raw=AsyncMock(),
                ),
            ),
            patch.object(app, "_badge", AsyncMock()),
            patch.object(app, "_notify_writes_blocked", side_effect=slow_notify),
        ):
            await app.amain(True, client)

        self.assertTrue(notify_started.is_set())
        self.assertTrue(notify_cancelled.is_set())


if __name__ == "__main__":
    unittest.main()
