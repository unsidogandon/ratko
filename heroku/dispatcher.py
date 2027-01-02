"""Processes incoming events and dispatches them to appropriate handlers"""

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
import collections
import contextlib
import copy
import datetime
import html
import logging
from collections.abc import Callable
import re
import sys
import time
import traceback
from types import FunctionType, SimpleNamespace

from herokutl import events
from herokutl.errors import FloodWaitError, RPCError
from herokutl.tl.types import Message

from . import main, security, utils
from ._internal import redact
from .database import Database
from .loader import Modules
from .tl_cache import CustomTelegramClient
from .types import (
    _get_module_owner,
    _is_module_unloading,
    _run_managed_module_coro,
)

logger = logging.getLogger(__name__)

MESSAGE_STATES_LIMIT = 1000
_REACTION_EDIT_WINDOW = 10.0

# Keys for layout switch
_LAYOUT_TRANSLATION = str.maketrans(
    'ёйцукенгшщзхъфывапролджэячсмитьбю.Ё"№;%:?ЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ,'
    + "`qwertyuiop[]asdfghjkl;'zxcvbnm,./~@#$%^&QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?",
    "`qwertyuiop[]asdfghjkl;'zxcvbnm,./~@#$%^&QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?"
    + 'ёйцукенгшщзхъфывапролджэячсмитьбю.Ё"№;%:?ЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ,',
)

ALL_TAGS = [
    "no_commands",
    "only_commands",
    "out",
    "in",
    "only_messages",
    "editable",
    "no_media",
    "only_media",
    "only_photos",
    "only_videos",
    "only_audios",
    "only_docs",
    "only_stickers",
    "only_inline",
    "only_channels",
    "only_groups",
    "only_pm",
    "no_pm",
    "no_channels",
    "no_groups",
    "no_inline",
    "no_stickers",
    "no_docs",
    "no_audios",
    "no_videos",
    "no_photos",
    "no_forwards",
    "no_reply",
    "no_mention",
    "mention",
    "only_reply",
    "only_forwards",
    "startswith",
    "endswith",
    "contains",
    "regex",
    "filter",
    "from_id",
    "chat_id",
    "thumb_url",
    "alias",
    "aliases",
]

# Tag checks for _handle_tags_ext. Module-level so the mapping (37 lambdas)
# is built once at import instead of being reconstructed on every call,
# which happens per watcher and per command-handler candidate per message.
# Each check receives the inspected message and the handler function.
_TAG_CHECKS = {
    "out": lambda m, func: getattr(m, "out", True),
    "in": lambda m, func: not getattr(m, "out", True),
    "only_messages": lambda m, func: isinstance(m, Message),
    "editable": lambda m, func: (
        not getattr(m, "out", False)
        and not getattr(m, "fwd_from", False)
        and not getattr(m, "sticker", False)
        and not getattr(m, "via_bot_id", False)
    ),
    "no_media": lambda m, func: (
        not isinstance(m, Message) or not getattr(m, "media", False)
    ),
    "only_media": lambda m, func: isinstance(m, Message)
    and getattr(m, "media", False),
    "only_photos": lambda m, func: utils.mime_type(m).startswith("image/"),
    "only_videos": lambda m, func: utils.mime_type(m).startswith("video/"),
    "only_audios": lambda m, func: utils.mime_type(m).startswith("audio/"),
    "only_stickers": lambda m, func: getattr(m, "sticker", False),
    "only_docs": lambda m, func: getattr(m, "document", False),
    "only_inline": lambda m, func: getattr(m, "via_bot_id", False),
    "only_channels": lambda m, func: (
        getattr(m, "is_channel", False) and not getattr(m, "is_group", False)
    ),
    "no_channels": lambda m, func: not getattr(m, "is_channel", False),
    "no_groups": lambda m, func: (
        not getattr(m, "is_group", False)
        or getattr(m, "is_private", False)
        or getattr(m, "is_channel", False)
    ),
    "only_groups": lambda m, func: (
        getattr(m, "is_group", False)
        or not getattr(m, "is_private", False)
        and not getattr(m, "is_channel", False)
    ),
    "no_pm": lambda m, func: not getattr(m, "is_private", False),
    "only_pm": lambda m, func: getattr(m, "is_private", False),
    "no_inline": lambda m, func: not getattr(m, "via_bot_id", False),
    "no_stickers": lambda m, func: not getattr(m, "sticker", False),
    "no_docs": lambda m, func: not getattr(m, "document", False),
    "no_audios": lambda m, func: not utils.mime_type(m).startswith("audio/"),
    "no_videos": lambda m, func: not utils.mime_type(m).startswith("video/"),
    "no_photos": lambda m, func: not utils.mime_type(m).startswith("image/"),
    "no_forwards": lambda m, func: not getattr(m, "fwd_from", False),
    "no_reply": lambda m, func: not getattr(m, "reply_to_msg_id", False),
    "only_forwards": lambda m, func: getattr(m, "fwd_from", False),
    "only_reply": lambda m, func: getattr(m, "reply_to_msg_id", False),
    "mention": lambda m, func: getattr(m, "mentioned", False),
    "no_mention": lambda m, func: not getattr(m, "mentioned", False),
    "startswith": lambda m, func: (
        isinstance(m, Message) and m.raw_text.startswith(func.startswith)
    ),
    "endswith": lambda m, func: (
        isinstance(m, Message) and m.raw_text.endswith(func.endswith)
    ),
    "contains": lambda m, func: isinstance(m, Message) and func.contains in m.raw_text,
    "filter": lambda m, func: callable(func.filter) and func.filter(m),
    "from_id": lambda m, func: getattr(m, "sender_id", None) == func.from_id,
    "chat_id": lambda m, func: utils.get_chat_id(m)
    == (
        int(s[4:])
        if (s := str(func.chat_id)).startswith("-100")
        else func.chat_id
    ),
    "regex": lambda m, func: (
        isinstance(m, Message) and re.search(func.regex, m.raw_text)
    ),
}


_TAG_KEYS_CACHE: dict[tuple, tuple[str, ...]] = {}
_GREP_ESCAPE_RE = re.compile(r"\|\| ?grep")
_GREP_MATCH_RE = re.compile(r".+\| ?grep (.+)")
_GREP_STRIP_RE = re.compile(r"\| ?grep.+")
_GREP_UNGREP_RE = re.compile(r"-v (.+)")
_GREP_SPLIT_RE = re.compile(r"(.+) -v .+")


def _decrement_ratelimit(delay, data, key, severity):
    def inner():
        data[key] = max(0, data[key] - severity)

    asyncio.get_running_loop().call_later(delay, inner)


class CommandDispatcher:
    def __init__(
        self,
        modules: Modules,
        client: CustomTelegramClient,
        db: Database,
    ):
        self._modules = modules
        self._client = client
        self.client = client
        self._db = db

        self._message_states: collections.OrderedDict[tuple[int, int], int] = (
            collections.OrderedDict()
        )

        self._ratelimit_storage_user = collections.defaultdict(int)
        self._ratelimit_storage_chat = collections.defaultdict(int)
        self._ratelimit_max_user = db.get(__name__, "ratelimit_max_user", 30)
        self._ratelimit_max_chat = db.get(__name__, "ratelimit_max_chat", 100)

        self.security = security.SecurityManager(client, db)

        self.check_security = self.security.check
        self._me = self._client.heroku_me.id
        self._cached_usernames = set()

        if self._client.heroku_me.username:
            self._cached_usernames.add(self._client.heroku_me.username.lower())

        if self._client.heroku_me.usernames:
            self._cached_usernames.update(
                u.username.lower()
                for u in getattr(self._client.heroku_me, "usernames", [])
            )

        self._cached_usernames.add(str(self._client.heroku_me.id))

        self.raw_handlers = []

    @staticmethod
    def _patch_message_emoji_methods(message: Message) -> Message:
        if not isinstance(message, Message) or getattr(
            message, "_heroku_exteragram_wrapped", False
        ):
            return message

        def transform(value):
            return (
                utils.replace_tg_emoji_tags(value, message)
                if isinstance(value, str)
                else value
            )

        def wrap(method):
            async def wrapped(*args, **kwargs):
                if utils.should_replace_tg_emoji_tags(
                    kwargs.get("parse_mode", ()),
                    default_parse_mode=getattr(
                        getattr(message, "client", None), "parse_mode", None
                    ),
                    formatting_entities=kwargs.get("formatting_entities"),
                ):
                    if args:
                        args = (transform(args[0]), *args[1:])
                    for key in ("text", "message", "caption"):
                        if key in kwargs and isinstance(kwargs[key], str):
                            kwargs[key] = transform(kwargs[key])
                return await method(*args, **kwargs)

            return wrapped

        for name in ("edit", "respond", "reply"):
            try:
                setattr(message, name, wrap(getattr(message, name)))
            except Exception:
                # Some message subclasses expose read-only methods.
                continue
        message._heroku_exteragram_wrapped = True
        return message

    async def _handle_ratelimit(self, message: Message, func: Callable) -> bool:
        if await self.security.check(message, security.OWNER):
            return True

        func = getattr(func, "__func__", func)
        ret = True
        chat = self._ratelimit_storage_chat[message.chat_id]

        if message.sender_id:
            user = self._ratelimit_storage_user[message.sender_id]
            severity = (5 if getattr(func, "ratelimit", False) else 2) * (
                (user + chat) // 30 + 1
            )
            user += severity
            self._ratelimit_storage_user[message.sender_id] = user
            if user > self._ratelimit_max_user:
                ret = False

            _decrement_ratelimit(
                self._ratelimit_max_user * severity,
                self._ratelimit_storage_user,
                message.sender_id,
                severity,
            )
        else:
            severity = (5 if getattr(func, "ratelimit", False) else 2) * (
                chat // 15 + 1
            )

        chat += severity
        self._ratelimit_storage_chat[message.chat_id] = chat

        if chat > self._ratelimit_max_chat:
            ret = False

        _decrement_ratelimit(
            self._ratelimit_max_chat * severity,
            self._ratelimit_storage_chat,
            message.chat_id,
            severity,
        )

        return ret

    def _handle_grep(self, message: Message) -> Message:
        raw_text = message.raw_text or ""
        if "|" not in raw_text or "grep" not in raw_text:
            return message

        # Allow escaping grep with double stick
        if "||grep" in message.text or "|| grep" in message.text:
            message.raw_text = _GREP_ESCAPE_RE.sub("| grep", message.raw_text)
            message.text = _GREP_ESCAPE_RE.sub("| grep", message.text)
            message.message = _GREP_ESCAPE_RE.sub("| grep", message.message)
            return message

        grep_match = _GREP_MATCH_RE.search(raw_text)
        if not grep_match:
            return message

        grep = grep_match.group(1)
        message.text = _GREP_STRIP_RE.sub("", message.text)
        message.raw_text = _GREP_STRIP_RE.sub("", message.raw_text)
        message.message = _GREP_STRIP_RE.sub("", message.message)

        ungrep = False

        if grep.startswith("-v "):
            ungrep = grep[3:]
            grep = False
        elif ungrep_match := _GREP_UNGREP_RE.search(grep):
            ungrep = ungrep_match.group(1)
            grep = _GREP_SPLIT_RE.sub(r"\g<1>", grep)

        grep = utils.escape_html(grep).strip() if grep else False
        ungrep = utils.escape_html(ungrep).strip() if ungrep else False

        old_edit = message.edit
        old_reply = message.reply
        old_respond = message.respond

        def process_text(text: str, *, rich: bool = False) -> str:
            nonlocal grep, ungrep
            res = []
            if rich:
                from .utils.grep import filter_rich_lines

                res = filter_rich_lines(
                    text,
                    html.unescape(grep) if grep else "",
                    html.unescape(ungrep) if ungrep else "",
                )

            for line in ([] if rich else text.split("\n")):
                if (
                    grep
                    and grep in utils.remove_html(line)
                    and (not ungrep or ungrep not in utils.remove_html(line))
                ):
                    res.append(
                        utils.remove_html(
                            line, escape=True, keep_emojis=True
                        ).replace(grep, f"<u>{grep}</u>")
                    )

                if not grep and ungrep and ungrep not in utils.remove_html(line):
                    res.append(
                        utils.remove_html(line, escape=True, keep_emojis=True)
                    )

            cont = (
                (f"contain <b>{grep}</b>" if grep else "")
                + (" and" if grep and ungrep else "")
                + ((" do not contain <b>" + ungrep + "</b>") if ungrep else "")
            )

            if res:
                text = f"<i>💬 Lines that {cont}:</i>\n" + "\n".join(res)
            else:
                text = f"💬 <i>No lines that {cont}</i>"

            return text

        async def my_edit(text, *args, **kwargs):
            text = process_text(text)
            kwargs["parse_mode"] = "HTML"
            return await old_edit(text, *args, **kwargs)

        async def my_reply(text, *args, **kwargs):
            text = process_text(text)
            kwargs["parse_mode"] = "HTML"
            return await old_reply(text, *args, **kwargs)

        async def my_respond(text, *args, **kwargs):
            text = process_text(text)
            kwargs["parse_mode"] = "HTML"
            kwargs.setdefault("reply_to", utils.get_topic(message))
            return await old_respond(text, *args, **kwargs)

        message.edit = my_edit
        message.reply = my_reply
        message.respond = my_respond

        def process_rich(text: str) -> str:
            return "".join(
                f"<p>{line}</p>" for line in process_text(text, rich=True).split("\n")
            )

        message._heroku_grep_rich = process_rich
        message.heroku_grepped = True

        return message

    def _keep_message_state(self) -> bool:
        settings = self._modules.lookup("settings")
        try:
            return bool(settings.config["keep_message_state"]) if settings else True
        except Exception:
            return True

    def _remember_state(self, message: Message) -> None:
        if not self._keep_message_state():
            self._message_states.clear()
            return

        key = (utils.get_chat_id(message), message.id)
        self._message_states[key] = hash(message.message)
        self._message_states.move_to_end(key)
        while len(self._message_states) > MESSAGE_STATES_LIMIT:
            self._message_states.popitem(last=False)

    def _is_reaction_update(
        self, event: events.NewMessage | events.MessageEdited
    ) -> bool:
        if not getattr(event, "reactions", False):
            return False

        if not self._keep_message_state():
            return True

        message = event.message
        state = self._message_states.get((utils.get_chat_id(message), message.id))
        if state is None:
            edit_date = getattr(event, "edit_date", None)
            if edit_date is None:
                edit_date = getattr(message, "edit_date", None)
            if edit_date is None:
                return True

            if isinstance(edit_date, datetime.datetime):
                if edit_date.tzinfo is None:
                    edit_ts = edit_date.replace(
                        tzinfo=datetime.timezone.utc
                    ).timestamp()
                else:
                    edit_ts = edit_date.timestamp()
            elif isinstance(edit_date, (int, float)) and not isinstance(
                edit_date, bool
            ):
                edit_ts = float(edit_date)
            else:
                return True

            return abs(time.time() - edit_ts) > _REACTION_EDIT_WINDOW

        return state == hash(message.message)

    async def _handle_command(
        self,
        event: events.NewMessage | events.MessageDeleted,
        watcher: bool = False,
        selected: Callable | None = None,
    ) -> bool | tuple[Message, str, str, callable]:
        if not hasattr(event, "message") or not hasattr(event.message, "message"):
            return False

        initiator = getattr(event, "sender_id", 0)

        prefixes = utils.user_prefixes(
            self._db, main.__name__, initiator, self._client.tg_id
        )

        # No utils.censor here: its vars()-walk never reached a phone
        # attribute (Telethon keeps entities in _entities, and phones are
        # already masked by herokutl on every RPC result), so the call
        # was pure per-message overhead
        message = event.message

        if not event.message.message:
            return False

        prefix, _switch_layout = utils.match_prefix(
            event.message.message, prefixes, _LAYOUT_TRANSLATION
        )
        if prefix is None:
            return False

        if (
            message.out
            and len(message.message) > len(prefix) * 2
            and message.message.startswith(prefix * 2)
            and any(s != prefix for s in message.message)
        ):
            possible_cmd_str = message.message[len(prefix) * 2 :].strip()
            if not possible_cmd_str:
                return False
            possible_cmd = possible_cmd_str.split(maxsplit=1)[0].split("@", maxsplit=1)[0]

            _, func = self._modules.dispatch(possible_cmd)

            if func:
                if not watcher:
                    await message.edit(
                        message.message[len(prefix) :],
                        parse_mode=lambda s: (
                            s,
                            utils.relocate_entities(
                                message.entities, -len(prefix), message.message
                            )
                            or (),
                        ),
                    )
                return False

        _msg = (
            str.translate(message.message, _LAYOUT_TRANSLATION)
            if _switch_layout
            else message.message
        )

        reaction_update = selected is None and self._is_reaction_update(event)
        if reaction_update and not watcher:
            self._remember_state(event.message)

        if (
            event.sticker
            or event.dice
            or event.audio
            or event.via_bot_id
            or reaction_update
        ):
            return False

        blacklist_chats = self._db.get_nocopy(main.__name__, "blacklist_chats", [])
        whitelist_chats = self._db.get_nocopy(main.__name__, "whitelist_chats", [])
        whitelist_modules = self._db.get_nocopy(main.__name__, "whitelist_modules", [])

        if (chat_id := utils.get_chat_id(message)) in blacklist_chats or (
            whitelist_chats and chat_id not in whitelist_chats
        ):
            return False

        if not _msg or len(_msg.strip()) == len(prefix):
            return False  # Message is just the prefix

        _cmd = _msg[len(prefix) :]
        command = _cmd.strip().split(maxsplit=1)[0]
        tag = command.split("@", maxsplit=1)

        if len(tag) == 2:
            if tag[1] == "me":
                if not message.out:
                    return False
            elif tag[1].lower() not in self._cached_usernames:
                return False
        elif (
            event.out
            or event.mentioned
            and event.message is not None
            and event.message.message is not None
            and not any(
                f"@{username}" in command.lower() for username in self._cached_usernames
            )
        ):
            pass
        elif (
            not event.is_private
            and not self._db.get_nocopy(main.__name__, "no_nickname", False)
            and command not in self._db.get_nocopy(main.__name__, "nonickcmds", [])
            and initiator not in self._db.get_nocopy(main.__name__, "nonickusers", [])
            and not self.security.check_tsec(initiator, command)
            and utils.get_chat_id(event)
            not in self._db.get_nocopy(main.__name__, "nonickchats", [])
        ):
            return False

        txt, handlers = self._modules.dispatch_candidates(tag[0])
        if selected is not None:
            handlers = [handler for handler in handlers if handler == selected]
        if not handlers:
            return False

        if message.is_channel and message.edit_date and not message.is_group:
            resolve_editor = getattr(self.security, "resolve_channel_editor", None)
            if resolve_editor is not None:
                editor_id = await resolve_editor(message)
            else:
                editor_id = await security._resolve_channel_editor_uncached(
                    self._client, chat_id, message.id
                )
            if editor_id != self._client.tg_id:
                if editor_id is not None:
                    logger.debug("Ignoring edit in channel")
                return False

        _cmd_offset = len(prefix) + len(_cmd) - len(_cmd.strip())
        filter_event = type(event).__new__(type(event))
        filter_event.__dict__.update(event.__dict__)
        message = type(message).__new__(type(message))
        message.__dict__.update(event.message.__dict__)
        filter_event.__dict__["message"] = message
        if not watcher:
            new_text = prefix + txt + _msg[_cmd_offset + len(command) :]
            if new_text != message.message:
                offset = len(new_text) - len(message.message)
                if offset and message.entities:
                    entities = []
                    for entity in message.entities:
                        cloned = type(entity).__new__(type(entity))
                        cloned.__dict__.update(entity.__dict__)
                        entities.append(cloned)
                    message.entities = entities
                    utils.relocate_entities(message.entities, offset)
                message._text = None
                message.message = new_text

        available = []
        for handler in handlers:
            module_key = f"{chat_id}.{handler.__self__.__module__}"
            if module_key in blacklist_chats or (
                whitelist_modules and module_key not in whitelist_modules
            ):
                continue
            if not await self.security.check(
                message, handler, usernames=self._cached_usernames
            ):
                continue
            if await self._handle_tags(filter_event, handler):
                continue
            available.append(handler)
        if not available:
            return False
        if not watcher:
            self._remember_state(event.message)
        if len(available) > 1 and not watcher:
            await self._choose_command(event, txt, available)
            return False
        func = available[-1]
        if not await self._handle_ratelimit(message, func):
            return False

        if (
            self._db.get_nocopy(main.__name__, "grep", False)
            and not watcher
            and getattr(func.__self__.__class__, "__name__", "") != "TerminalMod"
        ):
            message = self._handle_grep(message)

        message = self._patch_message_emoji_methods(message)
        return message, prefix, txt, func

    def _conflict_text(self, key):
        return self._modules.translator.getkey(
            f"heroku.modules.command_conflicts.{key}"
        )

    def _conflict_allowed_users(self, event) -> set[int]:
        sender_id = getattr(event, "sender_id", None)
        chat_id = getattr(event, "chat_id", None)
        if chat_id is None and hasattr(event, "message"):
            chat_id = getattr(event.message, "chat_id", None)
        is_private = bool(
            getattr(event, "is_private", False)
            or getattr(getattr(event, "message", None), "is_private", False)
        )
        is_channel_or_anon = (
            sender_id is None
            or (isinstance(sender_id, int) and sender_id <= 0)
            or (not is_private and chat_id is not None and sender_id == chat_id)
        )
        if is_channel_or_anon:
            allowed: set[int] = set()
            tg_id = getattr(getattr(self, "_client", None), "tg_id", None)
            if isinstance(tg_id, int):
                allowed.add(tg_id)
            for uid in getattr(getattr(self, "security", None), "owner", None) or ():
                if isinstance(uid, int):
                    allowed.add(uid)
            return allowed
        return {sender_id} if isinstance(sender_id, int) else set()

    async def _choose_command(self, event, text, handlers):
        allowed = self._conflict_allowed_users(event)
        state = {"author": event.sender_id, "allowed": allowed, "used": False}
        buttons = []
        for handler in handlers:
            module = handler.__self__
            cls_strings = getattr(module.__class__, "strings", None)
            try:
                name = module.strings["name"]
            except (KeyError, TypeError, AttributeError):
                name = (
                    (cls_strings.get("name") if isinstance(cls_strings, dict) else None)
                    or getattr(module, "name", None)
                    or module.__class__.__name__
                )
            buttons.append(
                [
                    {
                        "text": name,
                        "emoji_id": "5872695159631647090",
                        "callback": self._run_chosen_command,
                        "args": (event, handler, state),
                    }
                ]
            )
        try:
            form = await self._modules.inline.form(
                text=self._conflict_text("choose").format(
                    utils.escape_html(text)
                ),
                message=utils.get_chat_id(event),
                reply_to=event.message.id,
                reply_markup=buttons,
                force_me=True,
                always_allow=sorted(allowed),
                ttl=120,
            )
        except Exception:
            logger.exception("Unable to show command selection")
            form = False
        if not form:
            await utils.answer(event.message, self._conflict_text("failed"))

    async def _run_chosen_command(self, call, event, handler, state):
        allowed = state.get("allowed")
        if allowed is None:
            author = state.get("author")
            chat_id = getattr(event, "chat_id", None)
            if chat_id is None and hasattr(event, "message"):
                chat_id = getattr(event.message, "chat_id", None)
            is_private = bool(
                getattr(event, "is_private", False)
                or getattr(getattr(event, "message", None), "is_private", False)
            )
            if (
                isinstance(author, int)
                and author > 0
                and (is_private or chat_id is None or author != chat_id)
            ):
                allowed = {author}
            else:
                allowed = self._conflict_allowed_users(event)
        if call.from_user.id not in allowed:
            await call.answer(self._conflict_text("denied"), show_alert=True)
            return
        if state["used"]:
            await call.answer(self._conflict_text("used"), show_alert=True)
            return
        state["used"] = True
        result = await self._handle_command(event, selected=handler)
        if not result:
            await call.edit(self._conflict_text("unavailable"), reply_markup=[])
            return
        message, _, _, func = result
        try:
            await call.delete()
        except Exception:
            logger.exception("Unable to delete command selection")
        asyncio.ensure_future(self.future_dispatcher(func, message, self.command_exc))

    async def handle_raw(self, event: events.Raw):
        """Handle raw events."""
        for handler in tuple(self.raw_handlers):
            owner = _get_module_owner(handler)
            if _is_module_unloading(owner):
                continue
            if isinstance(event, tuple(handler.updates)):
                try:
                    await _run_managed_module_coro(owner, handler(event))
                except Exception as e:
                    logger.exception("Error in raw handler %s: %s", handler.id, e)

    async def handle_command(
        self,
        event: events.NewMessage | events.MessageDeleted,
    ):
        """Handle all commands"""
        message = await self._handle_command(event)
        if not message:
            return

        message, _, _, func = message

        asyncio.ensure_future(
            self.future_dispatcher(
                func,
                message,
                self.command_exc,
            )
        )

    async def command_exc(self, _, message: Message):
        """Handle command exceptions."""
        exc = sys.exc_info()[1]
        # The caller stack for attribution is captured cheaply inside
        # find_caller (from_exc_info passes the record through); building a
        # full FrameInfo stack here cost milliseconds on every exception
        logger.exception("Command failed")
        if isinstance(exc, RPCError):
            if isinstance(exc, FloodWaitError):
                hours = exc.seconds // 3600
                minutes = (exc.seconds % 3600) // 60
                seconds = exc.seconds % 60
                fw_time = (
                    " ".join(
                        f"{value}{unit}"
                        for value, unit in ((hours, "h"), (minutes, "m"), (seconds, "s"))
                        if value
                    )
                    or "0s"
                )
                txt = (
                    self._client.loader.lookup("translations")
                    .strings("fw_error")
                    .format(
                        utils.escape_html(message.message),
                        fw_time,
                        type(exc.request).__name__,
                    )
                )
            else:
                txt = (
                    self._client.loader.lookup("translations")
                    .strings("rpc_error")
                    .format(
                        utils.escape_html(message.message),
                        utils.escape_html(str(exc)),
                    )
                )
        else:
            if not self._db.get(main.__name__, "inlinelogs", True):
                txt = (
                    "<tg-emoji emoji-id=5877477244938489129>🚫</tg-emoji><b> Call</b>"
                    f" <code>{utils.escape_html(message.message)}</code><b>"
                    " failed!</b>"
                )
            else:
                exc = "\n".join(traceback.format_exc().splitlines()[1:])
                txt = (
                    "<tg-emoji emoji-id=5877477244938489129>🚫</tg-emoji><b> Call</b>"
                    f" <code>{utils.escape_html(message.message)}</code><b>"
                    " failed!</b>\n\n<b>🧾 Logs:</b>\n<pre><code"
                    f' class="language-logs">{utils.escape_html(exc)}</code></pre>'
                )

        with contextlib.suppress(Exception):
            await (message.edit if message.out else message.reply)(redact(txt))

    async def watcher_exc(self, *_):
        # See command_exc: the caller stack is captured in find_caller
        logger.exception("Error running watcher")

    async def _handle_tags(
        self,
        event: events.NewMessage | events.MessageDeleted,
        func: Callable,
    ) -> bool:
        raw_func = getattr(func, "__func__", func)
        raw_type = type(raw_func)
        if raw_type is FunctionType or raw_type is SimpleNamespace:
            func_dict = raw_func.__dict__
            if not func_dict:
                return False
            if not func_dict.get("no_commands") and not func_dict.get("only_commands"):
                m = (
                    event
                    if isinstance(event, Message)
                    else getattr(event, "message", event)
                )
                key = tuple(func_dict)
                active = _TAG_KEYS_CACHE.get(key)
                if active is None:
                    active = tuple(tag for tag in ALL_TAGS if tag in func_dict)
                    if len(_TAG_KEYS_CACHE) >= 1024:
                        _TAG_KEYS_CACHE.clear()
                    _TAG_KEYS_CACHE[key] = active
                checks = _TAG_CHECKS
                for tag in active:
                    if func_dict.get(tag):
                        check = checks.get(tag)
                        if check is not None and not check(m, func):
                            return True
                return False
        return bool(await self._handle_tags_ext(event, func))

    async def _handle_tags_ext(
        self,
        event: events.NewMessage | events.MessageDeleted,
        func: Callable,
    ) -> str:
        """
        Handle tags.
        :param event: The event to handle.
        :param func: The function to handle.
        :return: The reason for the tag to fail.
        """
        m = event if isinstance(event, Message) else getattr(event, "message", event)

        raw_func = getattr(func, "__func__", func)
        raw_type = type(raw_func)
        if raw_type.__module__ in ("builtins", "types") and raw_type.__name__ in (
            "function",
            "SimpleNamespace",
        ):
            func_dict = raw_func.__dict__
            if not func_dict:
                return None

            if func_dict.get("no_commands") and await self._handle_command(
                event, watcher=True
            ):
                return "no_commands"
            if func_dict.get("only_commands") and not await self._handle_command(
                event, watcher=True
            ):
                return "only_commands"

            try:
                cache = _TAG_KEYS_CACHE
            except NameError:
                cache = None

            if cache is not None:
                key = tuple(func_dict)
                active = cache.get(key)
                if active is None:
                    active = tuple(tag for tag in ALL_TAGS if tag in func_dict)
                    if len(cache) >= 1024:
                        cache.clear()
                    cache[key] = active
            else:
                active = tuple(tag for tag in ALL_TAGS if tag in func_dict)

            checks = _TAG_CHECKS
            for tag in active:
                if func_dict.get(tag):
                    check = checks.get(tag)
                    if check is not None and not check(m, func):
                        return tag
            return None

        if getattr(func, "no_commands", False) and await self._handle_command(
            event, watcher=True
        ):
            return "no_commands"
        if getattr(func, "only_commands", False) and not await self._handle_command(
            event, watcher=True
        ):
            return "only_commands"

        checks = _TAG_CHECKS
        for tag in ALL_TAGS:
            if getattr(func, tag, False):
                check = checks.get(tag)
                if check is not None and not check(m, func):
                    return tag
        return None

    async def handle_incoming(
        self,
        event: events.NewMessage | events.MessageDeleted,
    ):
        """Handle all incoming messages"""
        # See _handle_command: censor was a no-op on Telethon messages
        message = getattr(event, "message", event)

        blacklist_chats = self._db.get_nocopy(main.__name__, "blacklist_chats", [])
        whitelist_chats = self._db.get_nocopy(main.__name__, "whitelist_chats", [])
        whitelist_modules = self._db.get_nocopy(main.__name__, "whitelist_modules", [])

        if (chat_id := utils.get_chat_id(message)) in blacklist_chats or (
            whitelist_chats and chat_id not in whitelist_chats
        ):
            logger.debug("Message is blocklisted")
            return

        # Read once per message instead of once per watcher
        bl = self._db.get_nocopy(main.__name__, "disabled_watchers", {})
        is_message = isinstance(message, Message)
        bl_chats_set = set(blacklist_chats) if blacklist_chats else ()
        wl_mods_set = set(whitelist_modules) if whitelist_modules else ()
        chat_prefix = f"{chat_id}." if bl_chats_set or wl_mods_set else None

        prepared = False
        for func in tuple(self._modules.watchers):
            if _is_module_unloading(_get_module_owner(func)):
                continue
            if chat_prefix is not None:
                mod_key = f"{chat_prefix}{func.__self__.__module__}"
                if mod_key in bl_chats_set or (wl_mods_set and mod_key not in wl_mods_set):
                    continue

            if bl and is_message:
                mod = func.__self__
                cls_strings = getattr(mod.__class__, "strings", None)
                mod_name = (
                    (cls_strings.get("name") if isinstance(cls_strings, dict) else None)
                    or getattr(mod, "name", None)
                    or mod.__class__.__name__
                )
                mod_rules = bl.get(str(mod_name))
                if mod_rules is not None and (
                    "*" in mod_rules
                    or chat_id in mod_rules
                    or "only_chats" in mod_rules
                    and message.is_private
                    or "only_pm" in mod_rules
                    and not message.is_private
                    or "out" in mod_rules
                    and not message.out
                    or "in" in mod_rules
                    and message.out
                ):
                    continue

            if await self._handle_tags(event, func):
                continue

            if _is_module_unloading(_get_module_owner(func)):
                continue

            # Avoid weird AttributeErrors in weird dochub modules by settings placeholder
            # of attributes
            if not prepared:
                message = self._patch_message_emoji_methods(message)
                for placeholder in ("text", "raw_text", "out"):
                    try:
                        if not hasattr(message, placeholder):
                            setattr(message, placeholder, "")
                    except UnicodeDecodeError:
                        pass
                prepared = True

            # Run watcher via ensure_future so in case user has a lot
            # of watchers with long actions, they can run simultaneously
            asyncio.ensure_future(
                self.future_dispatcher(
                    func,
                    message,
                    self.watcher_exc,
                )
            )

    async def future_dispatcher(
        self,
        func: Callable,
        message: Message,
        exception_handler: Callable,
        *args,
    ):
        # Will be used to determine, which client caused logging messages
        # parsed via _get_logging_caller
        _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        module = _get_module_owner(func)
        if module is not None:
            if _is_module_unloading(module):
                return
            if "_managed_tasks" not in module.__dict__:
                module._managed_tasks = set()
            module._managed_tasks.add(asyncio.current_task())
        try:
            await func(message)
        except Exception as e:
            await exception_handler(e, message, *args)
        finally:
            if module is not None:
                module._managed_tasks.discard(asyncio.current_task())
