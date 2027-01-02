"""Inline buttons, galleries and other Telethon bot stuff"""

# ©️ Dan Gazizullin, 2021-2023
# This file is a part of Hikka Userbot
# 🌐 https://github.com/hikariatama/Hikka
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

# ©️ Codrago, 2024-2030
# This file is a part of Heroku Userbot
# 🌐 https://github.com/coddrago/Heroku
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

import asyncio
import contextlib
import functools
import logging
import os
import sqlite3
import time
import typing

from herokutl import TelegramClient, events
from herokutl.errors.rpcerrorlist import (
    AccessTokenExpiredError,
    AccessTokenInvalidError,
    AuthKeyUnregisteredError,
    FloodWaitError,
    InputUserDeactivatedError,
    UserIsBlockedError,
    YouBlockedUserError,
)
from herokutl.sessions import SQLiteSession
from herokutl.tl.functions.contacts import UnblockRequest
from herokutl.tl.functions.messages import (
    GetDialogFiltersRequest,
    SetTypingRequest,
    UpdateDialogFilterRequest,
)
from herokutl.tl.types import (
    InputPeerUser,
    Message,
    SendMessageTypingAction,
    UpdateBotChatBoost,
    UpdateBotChatInviteRequester,
    UpdateBotGuestChatQuery,
    UpdateBotInlineSend,
    UpdateBotMessageReaction,
    UpdateBotMessageReactions,
    UpdateBotPrecheckoutQuery,
    UpdateBotShippingQuery,
    UpdateChannelParticipant,
    UpdateChatParticipant,
    UpdateMessagePoll,
    UpdateMessagePollVote,
)
from herokutl.utils import get_display_name

from .. import main, utils
from ..database import Database
from ..types import (
    InlineDownError,
    _get_module_owner,
    _is_module_unloading,
    _run_managed_module_coro,
)
from ..tl_cache import CustomTelegramClient
from ..translations import Translator
from .bot_pm import BotPM
from .events import Events
from .form import Form
from .gallery import Gallery
from .list import List
from .query_gallery import QueryGallery
from .tl import TelethonBot, web_document
from .token_obtainment import TokenObtainment
from .utils import Utils

logger = logging.getLogger(__name__)

if typing.TYPE_CHECKING:
    from ..loader import Modules

BotUpdateType = typing.Literal[
    "message",
    "edited_message",
    "channel_post",
    "edited_channel_post",
    "inline_query",
    "callback_query",
    "chosen_inline_result",
    "shipping_query",
    "pre_checkout_query",
    "poll",
    "poll_answer",
    "my_chat_member",
    "chat_member",
    "chat_join_request",
    "message_reaction",
    "message_reaction_count",
    "chat_boost",
    "removed_chat_boost",
    "guest_message",
]

_BOT_UPDATE_EVENTS: dict[BotUpdateType, typing.Callable[[], object]] = {
    # Default updates
    "message": lambda: events.NewMessage(),
    "edited_message": lambda: events.MessageEdited(),
    "channel_post": lambda: events.NewMessage(),
    "edited_channel_post": lambda: events.MessageEdited(),
    "inline_query": lambda: events.InlineQuery(),
    "callback_query": lambda: events.CallbackQuery(),
    # Raw-based
    "chosen_inline_result": lambda: events.Raw(types=UpdateBotInlineSend),
    "shipping_query": lambda: events.Raw(types=UpdateBotShippingQuery),
    "pre_checkout_query": lambda: events.Raw(types=UpdateBotPrecheckoutQuery),
    "poll": lambda: events.Raw(types=UpdateMessagePoll),
    "poll_answer": lambda: events.Raw(types=UpdateMessagePollVote),
    "my_chat_member": lambda: events.Raw(
        types=(UpdateChatParticipant, UpdateChannelParticipant)
    ),
    "chat_member": lambda: events.Raw(
        types=(UpdateChatParticipant, UpdateChannelParticipant)
    ),
    "chat_join_request": lambda: events.Raw(types=UpdateBotChatInviteRequester),
    "message_reaction": lambda: events.Raw(types=UpdateBotMessageReaction),
    "message_reaction_count": lambda: events.Raw(types=UpdateBotMessageReactions),
    "chat_boost": lambda: events.Raw(types=UpdateBotChatBoost),
    "removed_chat_boost": lambda: events.Raw(types=UpdateBotChatBoost),
    "guest_message": lambda: events.Raw(types=UpdateBotGuestChatQuery),
}


class InlineManager(
    Utils,
    Events,
    TokenObtainment,
    Form,
    Gallery,
    QueryGallery,
    List,
    BotPM,
):
    """
    Inline buttons, galleries and other Telethon bot stuff
    :param client: Telegram client
    :param db: Database instance
    :param allmodules: All modules
    :type client: heroku.tl_cache.CustomTelegramClient
    :type db: heroku.database.Database
    :type allmodules: heroku.loader.Modules
    """

    def __init__(
        self,
        client: CustomTelegramClient,
        db: Database,
        allmodules: "Modules",  # type: ignore  # noqa: F821
    ):
        """Initialize InlineManager to create forms"""
        self._client = client
        self._db = db
        self._allmodules = allmodules
        self.translator: Translator = allmodules.translator

        self._units: dict[str, dict] = {}
        self._custom_map: dict[str, callable] = {}
        self.fsm: dict[str, str] = {}
        self._error_events: dict[str, asyncio.Event] = {}
        # id(handler) -> (handler, name) cache for _reverse_method_lookup
        self._rev_lookup_cache: dict[int, tuple] = {}
        # Inline button callback-data index (see Events._iter_callback_buttons)
        self._callback_index: dict | None = None
        self._callback_index_built_at: float = 0.0

        self._markup_ttl = 60 * 60 * 24
        self.init_complete = False

        self._token = db.get("heroku.inline", "bot_token", False)

        self._me: int = None
        self._name: str = None
        self._bot_client: TelegramClient = None
        # Boot-time prewarm of the bot client (see prewarm_bot_client)
        self._bot_prewarm: asyncio.Future = None
        self._task: asyncio.Future = None
        self._cleaner_task: asyncio.Future = None
        self._post_init_task: asyncio.Future = None
        self._bot: TelethonBot = None
        self.bot_id: int = None
        self.bot_username: str = None
        self._bot_entity = None

        self._bot_update_handlers: dict[str, tuple[str, typing.Callable]] = {}
        self._bot_handler_refs: dict[str, tuple[typing.Callable, object]] = {}
        self._bot_handlers_attached: bool = False

    async def _cleaner(self):
        """Cleans outdated inline units"""
        while True:
            now = time.time()
            for unit_id, unit in self._units.copy().items():
                if not unit.get("ttl"):
                    unit["ttl"] = now + self._markup_ttl
                if unit["ttl"] <= now:
                    await self._unload_unit(unit_id)

            for callback_id, callback in self._custom_map.copy().items():
                if callback.get("unit_id") is not None:
                    if callback["unit_id"] not in self._units:
                        self._custom_map.pop(callback_id, None)
                    continue
                if not callback.get("ttl"):
                    callback["ttl"] = now + self._markup_ttl
                if callback["ttl"] <= now:
                    self._custom_map.pop(callback_id, None)

            await asyncio.sleep(5)

    @staticmethod
    def _web_document(url: str | None, **kwargs):
        return web_document(url, **kwargs)

    def _register_bot_handler(
        self,
        handler: typing.Callable,
        event_builder,
        *,
        handler_id: str | None = None,
    ):
        self._bot_client.add_event_handler(handler, event_builder)
        if handler_id:
            self._bot_handler_refs[handler_id] = (handler, event_builder)

    def _register_builtin_handlers(self):
        self._register_bot_handler(self._inline_handler, events.InlineQuery())
        self._register_bot_handler(self._callback_query_handler, events.CallbackQuery())
        self._register_bot_handler(
            self._chosen_inline_handler, events.Raw(types=UpdateBotInlineSend)
        )
        self._register_bot_handler(self._message_handler, events.NewMessage())

        for handler_id, (update_type, handler) in tuple(
            self._bot_update_handlers.items()
        ):
            self._attach_custom_handler(handler_id, update_type, handler)

        self._bot_handlers_attached = True

    def _cleanup_stale_bot_sessions(self, bot_uid: str):
        prefix = f"heroku-{self._me}-bot-"
        keep_stem = f"{prefix}{bot_uid}"

        try:
            entries = list(os.scandir(main.SESSIONS_DIR))
        except FileNotFoundError:
            return

        for entry in entries:
            if not entry.is_file() or not entry.name.startswith(prefix):
                continue

            if entry.name.split(".session", 1)[0] == keep_stem:
                continue

            try:
                os.remove(entry.path)
            except OSError:
                logger.exception(
                    "Failed to remove stale bot session file %s", entry.path
                )

    def prewarm_bot_client(self):
        """Start the inline bot client connection in the background.

        The bot session's MTProto handshake is network-bound, so it is
        kicked off while modules are still loading instead of running
        after them. The result is adopted by ``register_manager``; any
        failure simply falls back to the regular sequential start.
        """
        if not self._token or self._bot_client or self._bot_prewarm:
            return

        self._bot_prewarm = asyncio.ensure_future(self._prewarm_bot_client())

    async def _prewarm_bot_client(self):
        """Connect the bot client; returns ``(client, token)`` or ``None``."""
        token = self._token
        # register_manager assigns this only later, but the session path
        # and the stale-session cleanup both need it right now
        self._me = self._client.tg_id
        bot_uid = token.split(":", 1)[0]
        self._cleanup_stale_bot_sessions(bot_uid)
        client = TelegramClient(
            SQLiteSession(
                os.path.join(main.SESSIONS_DIR, f"heroku-{self._me}-bot-{bot_uid}")
            ),
            self._client.api_id,
            self._client.api_hash,
            receive_updates=True,
        )

        try:
            await client.start(bot_token=token)
        except asyncio.CancelledError:
            with contextlib.suppress(Exception):
                await client.disconnect()
            raise
        except Exception:
            logger.debug("Inline bot client prewarm failed", exc_info=True)
            with contextlib.suppress(Exception):
                await client.disconnect()
            return None

        client._ratko_prewarmed_started = True
        client._ratko_prewarmed_token = token
        return client, token

    async def _take_prewarmed_client(self):
        """Await and detach the prewarmed bot client, if any.

        A prewarm made for a different token (the token may have been
        replaced by ``_assert_token``/``restart_manager`` in between)
        is disconnected and discarded.
        """
        task, self._bot_prewarm = self._bot_prewarm, None
        if task is None:
            return None

        try:
            result = await task
        except Exception:
            logger.debug("Inline bot client prewarm failed", exc_info=True)
            return None

        if not result:
            return None

        client, token = result
        if token != self._token or self._bot_client:
            with contextlib.suppress(Exception):
                await client.disconnect()
            return None

        return client

    @property
    def bot(self) -> TelethonBot:
        """The inline bot. Raises `InlineDownError`, if it isn't running"""
        if self._bot is None:
            raise InlineDownError()
        return self._bot

    async def register_manager(
        self,
        after_break: bool = False,
        ignore_token_checks: bool = False,
        force_new_bot: bool = False,
    ):
        """
        Register manager
        :param after_break: Loop marker
        :param ignore_token_checks: If `True`, will not check for token
        :param force_new_bot: If `True`, will not search for an existing bot
            in BotFather and will create a brand new one instead
        :type after_break: bool
        :type ignore_token_checks: bool
        :type force_new_bot: bool
        :return: None
        :rtype: None
        """
        try:
            self._me = self._client.tg_id
            self._name = get_display_name(self._client.heroku_me)

            if not ignore_token_checks:
                is_token_asserted = await self._assert_token(
                    skip_search=force_new_bot
                )
                if not is_token_asserted:
                    self.init_complete = False
                    return

            if self._bot_client:
                await self._stop()

            self.init_complete = False
            self._bot_handlers_attached = False

            bot_uid = self._token.split(":", 1)[0]
            self._cleanup_stale_bot_sessions(bot_uid)
            # A client prewarmed during module loading may already be started
            # and connected, in which case we can skip the duplicate start() call
            prewarmed_client = await self._take_prewarmed_client()
            self._bot_client = prewarmed_client or TelegramClient(
                SQLiteSession(
                    os.path.join(
                        main.SESSIONS_DIR, f"heroku-{self._me}-bot-{bot_uid}"
                    )
                ),
                self._client.api_id,
                self._client.api_hash,
                receive_updates=True,
            )

            try:
                is_connected = getattr(self._bot_client, "is_connected", None)
                already_started = (
                    prewarmed_client is not None
                    and getattr(self._bot_client, "_ratko_prewarmed_started", False)
                    and getattr(self._bot_client, "_ratko_prewarmed_token", None)
                    == self._token
                    and callable(is_connected)
                    and bool(is_connected())
                )
                if not already_started:
                    await self._bot_client.start(bot_token=self._token)
                self._bot = TelethonBot(self._bot_client, self._client)
                self._register_builtin_handlers()
                self._bot_handlers_attached = True
                bot_me = await self._bot_client.get_me()
                if already_started and bot_me is None:
                    await self._bot_client.start(bot_token=self._token)
                    bot_me = await self._bot_client.get_me()
                telegram_id = bot_me.id
                self._bot_client._tg_id = telegram_id
                self._bot_client.tg_id = telegram_id
                self._bot_client.hikka_me = bot_me
                self._bot_client.heroku_me = bot_me
                self.bot_username = bot_me.username or next(
                    (
                        x.username
                        for x in (getattr(bot_me, "usernames", None) or ())
                        if getattr(x, "active", False) and getattr(x, "username", None)
                    ),
                    None,
                )
                self.bot_id = bot_me.id
                try:
                    if after_break:
                        self._bot_entity = await self._client.force_get_entity(
                            f"@{self.bot_username}"
                        )
                    else:
                        entity = await self._client.get_entity(f"@{self.bot_username}")
                        if getattr(entity, "id", None) != self.bot_id:
                            entity = await self._client.force_get_entity(
                                f"@{self.bot_username}"
                            )
                        self._bot_entity = entity
                except Exception:
                    self._bot_entity = self.bot_username
            except (
                AccessTokenExpiredError,
                AccessTokenInvalidError,
                AuthKeyUnregisteredError,
            ):
                logger.critical("Token expired, revoking...")
                self._bot_handlers_attached = False
                return await self._dp_revoke_token(False)
            except FloodWaitError as e:
                logger.error(
                    "Inline bot authorization flood wait: %ss. "
                    "Inline manager initialization skipped for this run.",
                    e.seconds,
                )
                self.init_complete = False
                self._bot_handlers_attached = False
                return False
            except sqlite3.OperationalError:
                logger.critical(
                    "Bot session database is locked, could not start bot client",
                    exc_info=True,
                )
                self.init_complete = False
                self._bot_handlers_attached = False
                return False

            if self._db.get("heroku.inline", "needs_inline_setup", False):
                try:
                    await self._configure_inline_bot(self.bot_username)
                except Exception:
                    pass

                self._db.set("heroku.inline", "needs_inline_setup", False)

            result = await self._ping_bot(after_break)
            if result is not True:
                return result

            self.init_complete = True

            prev_post_init = getattr(self, "_post_init_task", None)
            self._post_init_task = None
            if prev_post_init is not None:
                current_task = None
                with contextlib.suppress(RuntimeError):
                    current_task = asyncio.current_task()
                if prev_post_init is not current_task:
                    if not prev_post_init.done():
                        prev_post_init.cancel()
                    with contextlib.suppress(asyncio.CancelledError, Exception):
                        await prev_post_init
            self._post_init_task = asyncio.ensure_future(self._run_post_init())

            self._cleaner_task = asyncio.ensure_future(self._cleaner())
        except asyncio.CancelledError:
            with contextlib.suppress(Exception):
                await self._stop()
            raise

    async def _ensure_bot_folder(self):
        _folders = await self._client(GetDialogFiltersRequest())
        for folder in _folders.filters:
            folder_title = getattr(folder, "title", "")
            if getattr(folder_title, "text", folder_title) in {"Heroku", "Ratko"}:
                if any(
                    isinstance(peer, InputPeerUser) and peer.user_id == self.bot_id
                    for peer in folder.include_peers
                ):
                    break

                bot_peer = await self._client.get_input_entity(self.bot_id)
                folder.pinned_peers = [
                    bot_peer,
                    *[
                        peer
                        for peer in getattr(folder, "pinned_peers", [])
                        if peer != bot_peer
                    ],
                ]
                if (
                    hasattr(folder, "include_peers")
                    and bot_peer not in folder.include_peers
                ):
                    folder.include_peers = [bot_peer, *folder.include_peers]

                await self._client(
                    UpdateDialogFilterRequest(
                        folder.id,
                        folder,
                    )
                )
                break

    async def _run_post_init(self):
        try:
            await self._ensure_bot_folder()
        except asyncio.CancelledError:
            raise
        except Exception:
            logger.debug("Inline bot post-init task failed", exc_info=True)

    async def _ping_bot(
        self,
        after_break: bool = False,
    ) -> bool:
        try:
            await self._bot(
                SetTypingRequest(self._client.tg_id, SendMessageTypingAction())
            )
            return True
        except UserIsBlockedError:
            await self._client(UnblockRequest(id=self._bot_entity or self.bot_id))
            return True
        except Exception:
            pass

        try:
            bot_peer = self._bot_entity or self.bot_username
            m = await self._client.send_message(bot_peer, "/start ratko init")
        except (InputUserDeactivatedError, ValueError):
            self._db.set("heroku.inline", "bot_token", None)
            self._token = False

            if not after_break:
                return await self.restart_manager(
                    after_break=True, force_new_bot=True
                )

            self.init_complete = False
            return False
        except YouBlockedUserError:
            await self._client(UnblockRequest(id=bot_peer))
            try:
                m = await self._client.send_message(
                    bot_peer, "/start ratko init"
                )
            except Exception:
                logger.critical("Can't unblock users bot", exc_info=True)
                return False
        except Exception:
            self.init_complete = False
            logger.critical("Initialization of inline manager failed!", exc_info=True)
            return False

        await self._client.delete_messages(bot_peer, m)
        return True

    async def _stop(self):
        """Stop the bot"""
        post_init = getattr(self, "_post_init_task", None)
        self._post_init_task = None
        if post_init is not None:
            current_task = None
            with contextlib.suppress(RuntimeError):
                current_task = asyncio.current_task()
            if post_init is not current_task:
                if not post_init.done():
                    post_init.cancel()
                with contextlib.suppress(asyncio.CancelledError, Exception):
                    await post_init

        if self._task:
            self._task.cancel()
            self._task = None

        prewarm, self._bot_prewarm = self._bot_prewarm, None
        if prewarm is not None:
            # A prewarm that completed but was never adopted (e.g. an
            # exception before register_manager reached the adoption)
            # must not leave a connected client behind
            if (
                prewarm.done()
                and not prewarm.cancelled()
                and prewarm.exception() is None
            ):
                result = prewarm.result()
                if isinstance(result, tuple):
                    with contextlib.suppress(Exception):
                        await result[0].disconnect()

            prewarm.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await prewarm

        bot_client = self._bot_client
        self._bot_client = None
        if bot_client:
            try:
                await bot_client.disconnect()
            except Exception as e:
                logger.warning("Failed to disconnect inline bot cleanly: %s", e)
                with contextlib.suppress(Exception):
                    bot_client.session.close()

        if self._cleaner_task:
            self._cleaner_task.cancel()
            self._cleaner_task = None

        self.init_complete = False
        self._bot_handlers_attached = False
        handler_refs = getattr(self, "_bot_handler_refs", None)
        if isinstance(handler_refs, dict):
            handler_refs.clear()
        self._bot = None
        self.bot_id = None
        self.bot_username = None
        self._bot_entity = None

    async def restart_manager(
        self,
        after_break: bool = False,
        force_new_bot: bool = False,
    ):
        """Restart the inline bot after its token changes."""
        await self._stop()
        self._token = self._db.get("heroku.inline", "bot_token", False)
        return await self.register_manager(
            after_break=after_break,
            force_new_bot=force_new_bot,
        )

    async def _restart_polling(self):
        """Kept for API compatibility; Telethon handlers are updated in-place."""
        return

    def _attach_custom_handler(
        self,
        handler_id: str,
        update_type: str,
        handler: typing.Callable,
    ):
        builder_factory = _BOT_UPDATE_EVENTS.get(update_type)
        if not builder_factory or not self._bot_client:
            return

        old_ref = self._bot_handler_refs.pop(handler_id, None)
        if old_ref is not None:
            self._bot_client.remove_event_handler(*old_ref)

        event_builder = builder_factory()
        owner = _get_module_owner(handler)

        @functools.wraps(handler)
        async def _managed_bot_update_handler(event):
            if _is_module_unloading(owner):
                return
            await _run_managed_module_coro(owner, handler(event))

        self._register_bot_handler(
            _managed_bot_update_handler, event_builder, handler_id=handler_id
        )

    def register_bot_update_handler(
        self,
        handler_id: str,
        update_type: str,
        handler: typing.Callable,
    ):
        """
        Register a bot update handler from a module
        :param handler_id: Unique handler ID (use uuid4)
        :param update_type: One of the supported Telegram update types
        :param handler: Async callable to handle the update
        """
        if update_type not in _BOT_UPDATE_EVENTS:
            logger.warning(
                "Unsupported bot update type: %s (handler_id=%s)",
                update_type,
                handler_id,
            )
            return

        self._bot_update_handlers[handler_id] = (update_type, handler)
        logger.debug(
            "Registered bot update handler %s for update type %s",
            handler_id,
            update_type,
        )

        handlers_attached = getattr(self, "_bot_handlers_attached", None)
        if self._bot_client and (
            handlers_attached is True
            or (handlers_attached is None and self.init_complete)
        ):
            self._attach_custom_handler(handler_id, update_type, handler)

    def unregister_bot_update_handler(self, handler_id: str):
        """
        Unregister a bot update handler and rebuild dispatcher
        :param handler_id: Handler ID to remove
        """
        if handler_id not in self._bot_update_handlers:
            return

        del self._bot_update_handlers[handler_id]
        handler_ref = self._bot_handler_refs.pop(handler_id, None)
        logger.debug("Unregistered bot update handler %s", handler_id)

        if not self._bot_client or not handler_ref:
            return

        handler, event_builder = handler_ref
        self._bot_client.remove_event_handler(handler, event_builder)

    async def _invoke_unit(
        self,
        unit_id: str,
        message: Message,
        reply_to: Message | int | None = None,
    ) -> Message:
        event = asyncio.Event()
        self._error_events[unit_id] = event

        q: "InlineResults" = None  # type: ignore  # noqa: F821
        exception: Exception = None

        async def result_getter():
            nonlocal unit_id, q
            try:
                q = await self._client.inline_query(self.bot_username, unit_id)
            except Exception:
                logger.exception("Inline query for unit %s failed", unit_id)

        async def event_poller():
            try:
                await asyncio.wait_for(event.wait(), timeout=10)
            except asyncio.TimeoutError:
                logger.debug("Inline query for unit %s timed out after 10s", unit_id)
                return

        result_getter_task = asyncio.ensure_future(result_getter())
        event_poller_task = asyncio.ensure_future(event_poller())

        tasks = (result_getter_task, event_poller_task)
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            error = self._error_events.get(unit_id)
            if isinstance(error, Exception):
                exception = error
        finally:
            for task in tasks:
                if not task.done():
                    task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self._error_events.pop(unit_id, None)

        if exception:
            raise exception  # skipcq: PYL-E0702

        if not q:
            raise Exception("No query results")

        return await asyncio.wait_for(
            q[0].click(
                utils.get_chat_id(message) if isinstance(message, Message) else message,
                reply_to=(
                    reply_to
                    if reply_to is not None
                    else (
                        message.reply_to_msg_id if isinstance(message, Message) else None
                    )
                ),
            ),
            timeout=30,
        )

    async def _wait_for_unit(self, unit_id: str, timeout: float = 30) -> bool:
        """Wait for Telegram's chosen result, as upstream does, but bounded.

        Buttonless units legitimately have no ``inline_message_id``: Telegram
        only assigns it to results sent with a keyboard, and nothing needs
        it while there are no buttons to press or edits to make.
        """
        unit = self._units.get(unit_id)
        if unit is None:
            return False
        event = unit.get("future")
        try:
            if event is not None:
                await asyncio.wait_for(event.wait(), timeout=timeout)
        except asyncio.TimeoutError:
            logger.warning("Inline unit %s did not receive a chosen result", unit_id)
            await self._unload_unit(unit_id)
            return False
        except asyncio.CancelledError:
            await self._unload_unit(unit_id)
            raise
        if self._units.get(unit_id) is not unit:
            return False
        unit.pop("future", None)
        return True
