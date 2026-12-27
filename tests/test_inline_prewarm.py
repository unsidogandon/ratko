"""Inline bot client prewarm: adoption by register_manager,
token-mismatch handling and fallback semantics."""

import asyncio
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku.inline.core import InlineManager


class FakeClient:
    tg_id = 6816400085
    api_id = 1
    api_hash = "hash"

    def __init__(self):
        self.heroku_me = Mock()

    async def __call__(self, request):
        return Mock(filters=[])

    async def force_get_entity(self, username):
        return username


class FakeBotClient:
    def __init__(self):
        self.started = False
        self.disconnected = False
        self.bot_token = None
        self.me = Mock(id=42, username="mybot")

    async def start(self, bot_token=None):
        self.started = True
        self.bot_token = bot_token
        return self

    async def get_me(self):
        return self.me

    async def disconnect(self):
        self.disconnected = True


class FakeDB:
    def get(self, owner, key, default=None):
        return default

    def set(self, owner, key, value):
        pass


def make_manager(token="12345:abc"):
    manager = object.__new__(InlineManager)
    manager._token = token
    manager._bot_prewarm = None
    manager._bot_client = None
    manager._me = None
    manager._client = FakeClient()
    return manager


def patched_client_stack(record=None):
    """Patch TelegramClient/SQLiteSession/SESSIONS_DIR in core."""

    def factory(*args, **kwargs):
        client = FakeBotClient()
        if record is not None:
            record.append(client)
        return client

    return (
        patch("heroku.inline.core.TelegramClient", side_effect=factory),
        patch("heroku.inline.core.SQLiteSession", return_value=object()),
        patch("heroku.main.SESSIONS_DIR", "/tmp/opencode-prewarm-test"),
    )


class PrewarmUnitTest(unittest.IsolatedAsyncioTestCase):
    async def test_prewarm_skipped_without_token(self):
        manager = make_manager(token=False)
        manager.prewarm_bot_client()
        self.assertIsNone(manager._bot_prewarm)

    async def test_prewarm_skipped_when_client_exists(self):
        manager = make_manager()
        manager._bot_client = object()
        manager.prewarm_bot_client()
        self.assertIsNone(manager._bot_prewarm)

    async def test_prewarm_not_started_twice(self):
        manager = make_manager()
        manager._cleanup_stale_bot_sessions = Mock()
        record = []
        stack = patched_client_stack(record)
        with stack[0], stack[1], stack[2]:
            manager.prewarm_bot_client()
            first = manager._bot_prewarm
            manager.prewarm_bot_client()
            self.assertIs(manager._bot_prewarm, first)
            await first

    async def test_prewarm_connects_client(self):
        manager = make_manager()
        manager._cleanup_stale_bot_sessions = Mock()
        record = []
        stack = patched_client_stack(record)
        with stack[0], stack[1], stack[2]:
            manager.prewarm_bot_client()
            result = await manager._bot_prewarm

        client, token = result
        self.assertEqual(token, "12345:abc")
        self.assertTrue(client.started)
        self.assertEqual(client.bot_token, "12345:abc")
        self.assertEqual(record, [client])
        self.assertEqual(manager._me, FakeClient.tg_id)

    async def test_take_adopts_started_client(self):
        manager = make_manager()
        client = FakeBotClient()
        manager._bot_prewarm = asyncio.ensure_future(
            _resolve((client, "12345:abc"))
        )
        taken = await manager._take_prewarmed_client()
        self.assertIs(taken, client)
        self.assertIsNone(manager._bot_prewarm)
        self.assertFalse(client.disconnected)

    async def test_take_returns_none_without_prewarm(self):
        manager = make_manager()
        self.assertIsNone(await manager._take_prewarmed_client())

    async def test_take_drops_token_mismatch(self):
        manager = make_manager()
        client = FakeBotClient()
        manager._bot_prewarm = asyncio.ensure_future(
            _resolve((client, "12345:abc"))
        )
        manager._token = "99999:other"
        taken = await manager._take_prewarmed_client()
        self.assertIsNone(taken)
        self.assertTrue(client.disconnected)

    async def test_take_drops_when_client_already_set(self):
        manager = make_manager()
        client = FakeBotClient()
        manager._bot_prewarm = asyncio.ensure_future(
            _resolve((client, "12345:abc"))
        )
        manager._bot_client = object()
        taken = await manager._take_prewarmed_client()
        self.assertIsNone(taken)
        self.assertTrue(client.disconnected)

    async def test_take_swallows_failures(self):
        manager = make_manager()

        async def boom():
            raise RuntimeError("network hiccup")

        manager._bot_prewarm = asyncio.ensure_future(boom())
        self.assertIsNone(await manager._take_prewarmed_client())

    async def test_take_handles_failed_prewarm(self):
        manager = make_manager()
        manager._bot_prewarm = asyncio.ensure_future(_resolve(None))
        self.assertIsNone(await manager._take_prewarmed_client())

    async def test_failed_start_disconnects_and_returns_none(self):
        manager = make_manager()
        manager._cleanup_stale_bot_sessions = Mock()
        created = []

        def factory(*args, **kwargs):
            client = FakeBotClient()

            async def failing_start(bot_token=None):
                raise ConnectionError("no route to DC")

            client.start = failing_start
            created.append(client)
            return client

        with patch(
            "heroku.inline.core.TelegramClient", side_effect=factory
        ), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch(
            "heroku.main.SESSIONS_DIR", "/tmp/opencode-prewarm-test"
        ):
            manager.prewarm_bot_client()
            result = await manager._bot_prewarm

        self.assertIsNone(result)
        self.assertTrue(created[0].disconnected)

    async def test_stop_cancels_pending_prewarm(self):
        manager = make_manager()
        manager._task = None
        manager._cleaner_task = None
        manager._bot_client = None
        manager._units = {}
        manager._custom_map = {}
        manager.init_complete = True

        async def hanging():
            await asyncio.Event().wait()
            return object(), "12345:abc"

        task = asyncio.ensure_future(hanging())
        manager._bot_prewarm = task

        await manager._stop()

        self.assertIsNone(manager._bot_prewarm)
        self.assertTrue(task.cancelled())
        self.assertIsNone(manager._bot_client)

    async def test_stop_disconnects_completed_unadopted_prewarm(self):
        manager = make_manager()
        manager._task = None
        manager._cleaner_task = None
        manager._bot_client = None
        manager._units = {}
        manager._custom_map = {}
        manager.init_complete = True

        client = FakeBotClient()
        task = asyncio.ensure_future(_resolve((client, "12345:abc")))
        manager._bot_prewarm = task
        await task  # completed, but never adopted

        await manager._stop()

        self.assertTrue(client.disconnected)
        self.assertIsNone(manager._bot_prewarm)
        self.assertIsNone(manager._bot_client)


async def _resolve(value):
    return value


class RegisterManagerPrewarmTest(unittest.IsolatedAsyncioTestCase):
    async def test_register_manager_adopts_prewarmed_client(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()

        bot = FakeBotClient()
        manager._bot_prewarm = asyncio.ensure_future(
            _resolve((bot, "12345:abc"))
        )

        created = []

        def factory(*args, **kwargs):
            client = FakeBotClient()
            created.append(client)
            return client

        with patch(
            "heroku.inline.core.TelegramClient", side_effect=factory
        ), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch(
            "heroku.inline.core.TelethonBot"
        ), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()

        self.assertTrue(manager.init_complete)
        self.assertIs(manager._bot_client, bot)
        self.assertEqual(created, [])
        self.assertTrue(bot.started)
        self.assertEqual(manager.bot_username, "mybot")

    async def test_register_manager_falls_back_without_prewarm(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()

        created = []

        def factory(*args, **kwargs):
            client = FakeBotClient()
            created.append(client)
            return client

        with patch(
            "heroku.inline.core.TelegramClient", side_effect=factory
        ), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch(
            "heroku.inline.core.TelethonBot"
        ), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()

        self.assertTrue(manager.init_complete)
        self.assertEqual(len(created), 1)
        self.assertIs(manager._bot_client, created[0])
        self.assertTrue(created[0].started)

    async def test_register_manager_skips_duplicate_start_for_connected_prewarmed_client(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._post_init_task = None
        db_store = {}
        manager._db = SimpleNamespace(
            get=lambda o, k, d=None: db_store.get((o, k), d),
            set=lambda o, k, v: db_store.__setitem__((o, k), v),
        )
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()

        bot = FakeBotClient()
        bot.start = AsyncMock(side_effect=AssertionError("duplicate start must be skipped"))
        bot.is_connected = Mock(return_value=True)
        bot._ratko_prewarmed_started = True
        bot._ratko_prewarmed_token = "12345:abc"
        manager._bot_prewarm = asyncio.ensure_future(_resolve((bot, "12345:abc")))

        with patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()
            if manager._post_init_task is not None:
                await manager._post_init_task

        self.assertTrue(manager.init_complete)
        self.assertIs(manager._bot_client, bot)
        bot.start.assert_not_awaited()
        manager._ping_bot.assert_awaited_once_with(False)
        await manager._stop()

    async def test_prewarmed_started_without_matching_token_does_not_skip_start(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._post_init_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()

        bot = FakeBotClient()
        bot.start = AsyncMock(return_value=bot)
        bot.is_connected = Mock(return_value=True)
        bot._ratko_prewarmed_started = True
        # No _ratko_prewarmed_token attribute set -> must NOT skip start()
        manager._bot_prewarm = asyncio.ensure_future(_resolve((bot, "12345:abc")))

        with patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()
            if manager._post_init_task is not None:
                await manager._post_init_task

        bot.start.assert_awaited_once_with(bot_token="12345:abc")
        await manager._stop()

    async def test_register_manager_uses_cached_get_entity_with_stale_and_after_break_handling(self):
        def _setup_mgr():
            m = make_manager()
            m._name = None
            m._task = None
            m._cleaner_task = None
            m._post_init_task = None
            m._db = FakeDB()
            m._units = {}
            m._custom_map = {}
            m._assert_token = AsyncMock(return_value=True)
            m._cleanup_stale_bot_sessions = Mock()
            m._register_builtin_handlers = Mock()
            m._ping_bot = AsyncMock(return_value=True)
            m._cleaner = AsyncMock()
            return m

        # 1) Cache hit with matching bot_id does NOT call force_get_entity
        manager = _setup_mgr()
        cached_entity = SimpleNamespace(id=42, username="mybot")
        manager._client.get_entity = AsyncMock(return_value=cached_entity)
        manager._client.force_get_entity = AsyncMock(
            side_effect=AssertionError("force_get_entity should not be called on matching cache hit")
        )
        with patch("heroku.inline.core.TelegramClient", side_effect=lambda *a, **k: FakeBotClient()), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()
            if manager._post_init_task is not None:
                await manager._post_init_task
        self.assertIs(manager._bot_entity, cached_entity)
        manager._client.get_entity.assert_awaited_once_with("@mybot")
        await manager._stop()

        # 2) Stale cached entity with wrong id triggers force_get_entity refresh
        manager2 = _setup_mgr()
        stale_entity = SimpleNamespace(id=999, username="mybot")
        fresh_entity = SimpleNamespace(id=42, username="mybot")
        manager2._client.get_entity = AsyncMock(return_value=stale_entity)
        manager2._client.force_get_entity = AsyncMock(return_value=fresh_entity)
        with patch("heroku.inline.core.TelegramClient", side_effect=lambda *a, **k: FakeBotClient()), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager2.register_manager()
            if manager2._post_init_task is not None:
                await manager2._post_init_task
        self.assertIs(manager2._bot_entity, fresh_entity)
        manager2._client.get_entity.assert_awaited_once_with("@mybot")
        manager2._client.force_get_entity.assert_awaited_once_with("@mybot")
        await manager2._stop()

        # 3) Network error on get_entity falls back to bot_username without double-calling force_get_entity
        manager3 = _setup_mgr()
        manager3._client.get_entity = AsyncMock(side_effect=ConnectionError("network down"))
        manager3._client.force_get_entity = AsyncMock(
            side_effect=AssertionError("force_get_entity must not double-send on network error")
        )
        with patch("heroku.inline.core.TelegramClient", side_effect=lambda *a, **k: FakeBotClient()), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager3.register_manager()
            if manager3._post_init_task is not None:
                await manager3._post_init_task
        self.assertEqual(manager3._bot_entity, "mybot")
        manager3._client.get_entity.assert_awaited_once_with("@mybot")
        await manager3._stop()

        # 4) after_break=True calls force_get_entity directly
        manager4 = _setup_mgr()
        forced_entity = SimpleNamespace(id=42, username="mybot")
        manager4._client.get_entity = AsyncMock(
            side_effect=AssertionError("after_break=True should bypass get_entity")
        )
        manager4._client.force_get_entity = AsyncMock(return_value=forced_entity)
        with patch("heroku.inline.core.TelegramClient", side_effect=lambda *a, **k: FakeBotClient()), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager4.register_manager(after_break=True)
            if manager4._post_init_task is not None:
                await manager4._post_init_task
        self.assertIs(manager4._bot_entity, forced_entity)
        manager4._client.force_get_entity.assert_awaited_once_with("@mybot")
        await manager4._stop()

    async def test_prewarmed_get_me_none_falls_back_to_start_and_refetches(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._post_init_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()

        bot = FakeBotClient()
        bot.is_connected = Mock(return_value=True)
        bot._ratko_prewarmed_started = True
        bot._ratko_prewarmed_token = "12345:abc"
        bot.start = AsyncMock(return_value=bot)
        bot.get_me = AsyncMock(side_effect=[None, Mock(id=42, username="mybot")])
        manager._bot_prewarm = asyncio.ensure_future(_resolve((bot, "12345:abc")))

        with patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()
            if manager._post_init_task is not None:
                await manager._post_init_task

        bot.start.assert_awaited_once_with(bot_token="12345:abc")
        self.assertEqual(bot.get_me.await_count, 2)
        self.assertEqual(manager.bot_id, 42)
        await manager._stop()

    async def test_register_manager_pings_synchronously_defers_folder_and_stop_cancels_before_disconnect(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._post_init_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._cleaner = AsyncMock()

        gate = asyncio.Event()
        events_order = []

        async def sync_ping(after_break=False):
            events_order.append(("ping_done", after_break))
            return True

        async def slow_folder():
            events_order.append(("folder_start", None))
            try:
                await gate.wait()
            except asyncio.CancelledError:
                events_order.append(("post_init_cancelled", manager._bot is not None))
                raise

        manager._ping_bot = sync_ping
        manager._ensure_bot_folder = slow_folder

        bot_instance = FakeBotClient()

        async def tracked_disconnect():
            events_order.append(("disconnect", None))
            bot_instance.disconnected = True

        bot_instance.disconnect = tracked_disconnect

        with patch("heroku.inline.core.TelegramClient", return_value=bot_instance), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()

        # _ping_bot completed synchronously BEFORE register_manager returned,
        # while _ensure_bot_folder is deferred in _post_init_task
        self.assertTrue(manager.init_complete)
        self.assertEqual(events_order, [("ping_done", False)])
        self.assertIsNotNone(manager._post_init_task)
        self.assertFalse(manager._post_init_task.done())
        await asyncio.sleep(0)
        self.assertEqual(
            events_order,
            [("ping_done", False), ("folder_start", None)],
        )

        # _stop must cancel & await _post_init_task BEFORE disconnecting _bot_client
        task = manager._post_init_task
        await manager._stop()
        self.assertIsNone(manager._post_init_task)
        self.assertTrue(task.cancelled())
        self.assertEqual(
            events_order,
            [
                ("ping_done", False),
                ("folder_start", None),
                ("post_init_cancelled", True),
                ("disconnect", None),
            ],
        )

    async def test_reinvoking_register_manager_awaits_prev_post_init_cancellation(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._ping_bot = AsyncMock(return_value=True)
        manager._cleaner = AsyncMock()
        manager._ensure_bot_folder = AsyncMock()

        cleanup_finished = False

        async def lingering_prev():
            nonlocal cleanup_finished
            try:
                await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0)
                cleanup_finished = True

        prev_task = asyncio.ensure_future(lingering_prev())
        await asyncio.sleep(0)
        manager._post_init_task = prev_task

        with patch("heroku.inline.core.TelegramClient", side_effect=lambda *a, **k: FakeBotClient()), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            await manager.register_manager()

        self.assertTrue(prev_task.cancelled())
        self.assertTrue(cleanup_finished)
        if manager._post_init_task is not None:
            await manager._post_init_task
        await manager._stop()

    async def test_register_manager_stops_and_cleans_up_on_cancellation(self):
        manager = make_manager()
        manager._name = None
        manager._task = None
        manager._cleaner_task = None
        manager._post_init_task = None
        manager._db = FakeDB()
        manager._units = {}
        manager._custom_map = {}
        manager._assert_token = AsyncMock(return_value=True)
        manager._cleanup_stale_bot_sessions = Mock()
        manager._register_builtin_handlers = Mock()
        manager._cleaner = AsyncMock()
        manager._ensure_bot_folder = AsyncMock()

        ping_entered = asyncio.Event()

        async def blocking_ping(after_break=False):
            ping_entered.set()
            await asyncio.Event().wait()

        manager._ping_bot = blocking_ping
        bot_instance = FakeBotClient()

        with patch("heroku.inline.core.TelegramClient", return_value=bot_instance), patch(
            "heroku.inline.core.SQLiteSession", return_value=object()
        ), patch("heroku.inline.core.TelethonBot"), patch(
            "heroku.inline.core.get_display_name", return_value="Name"
        ):
            task = asyncio.create_task(manager.register_manager())
            await asyncio.wait_for(ping_entered.wait(), timeout=2.0)
            self.assertIs(manager._bot_client, bot_instance)
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task

        self.assertTrue(bot_instance.disconnected)
        self.assertIsNone(manager._bot_client)
        self.assertIsNone(manager._bot)
        self.assertFalse(manager.init_complete)


if __name__ == "__main__":
    unittest.main()
