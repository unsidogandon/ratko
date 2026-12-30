# ©️ Codrago, 2024-2030
# This file is a part of Heroku Userbot
# 🌐 https://github.com/coddrago/Heroku
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

import contextlib
import io
import json
import logging
import re
import typing

import herokutl
from herokutl.errors import RPCError, WebpageMediaEmptyError
from herokutl.tl.types import (
    Channel,
    Chat,
    InputDocument,
    InputReplyToMessage,
    Message,
    MessageMediaPhoto,
    MessageMediaDocument,
    MessageMediaWebPage,
    MessageReplyHeader,
)

from .other import _copy_tl
from .entity import get_chat_id, FormattingEntity

from ..inline.types import BotInlineCall, BotInlineMessage, InlineCall, InlineMessage
from ..types import HerokuReplyMarkup, ListLike

emoji_pattern = re.compile(
    "["
    "\U0001f600-\U0001f64f"  # emoticons
    "\U0001f300-\U0001f5ff"  # symbols & pictographs
    "\U0001f680-\U0001f6ff"  # transport & map symbols
    "\U0001f1e0-\U0001f1ff"  # flags (iOS)
    "]+",
    flags=re.UNICODE,
)

parser = herokutl.utils.sanitize_parse_mode("html")
logger = logging.getLogger(__name__)
TG_EMOJI_TAG_PATTERN = re.compile(
    r"<tg-emoji\s+emoji-id=(?:\"([^\"]+)\"|'([^']+)'|([^\s>]+))>(.*?)</tg-emoji>",
    flags=re.IGNORECASE | re.DOTALL,
)
LEGACY_EMOJI_TAG_PATTERN = re.compile(
    r"<emoji\s+document_id=(?:\"([^\"]+)\"|'([^']+)'|([^\s>]+))>(.*?)</emoji>",
    flags=re.IGNORECASE | re.DOTALL,
)


def use_exteragram_emoji_links(message: typing.Any) -> bool:
    if isinstance(message, Message):
        client = getattr(message, "client", None)
    elif hasattr(message, "loader") and hasattr(message, "heroku_me"):
        client = message
    else:
        client = getattr(message, "client", None)

    if client is None or getattr(
        getattr(client, "heroku_me", None), "premium", False
    ):
        return False

    loader = getattr(client, "loader", None)
    db = getattr(loader, "db", None)
    if db is None:
        return False

    getter = getattr(db, "get_nocopy", None) or db.get
    return bool(getter("HerokuSettingsMod", "exteragram_emoji", True))


def _emoji_links_target(message: typing.Any) -> typing.Any:
    """
    Resolve the client whose premium status governs tg-emoji link fallbacks.
    Inline objects are backed by their manager's userbot client.
    """
    if isinstance(message, Message) or (
        hasattr(message, "loader") and hasattr(message, "heroku_me")
    ):
        return message
    manager = getattr(message, "inline_manager", None)
    return getattr(manager, "_client", None) or message


def should_replace_tg_emoji_tags(
    parse_mode: typing.Any = (),
    *,
    default_parse_mode: typing.Any = None,
    formatting_entities: typing.Any = None,
) -> bool:
    if formatting_entities is not None:
        return False

    effective = default_parse_mode if parse_mode == () else parse_mode
    if effective is None or effective is False:
        return False

    if isinstance(effective, str):
        return effective.lower() in {"html", "htm"}

    return effective is parser


def replace_tg_emoji_tags(response: str, message: typing.Any) -> str:
    if not isinstance(response, str):
        return response

    has_tg = "<tg-emoji" in response
    has_legacy = "<emoji" in response
    if not has_tg and not has_legacy:
        return response

    if not use_exteragram_emoji_links(message):
        return response

    def replace(match: re.Match) -> str:
        emoji_id = match[1] or match[2] or match[3]
        return f'<a href="tg://emoji?id={emoji_id}">{match[4]}</a>'

    if has_tg:
        response = TG_EMOJI_TAG_PATTERN.sub(replace, response)
    if has_legacy or "<emoji" in response.lower():
        response = LEGACY_EMOJI_TAG_PATTERN.sub(replace, response)
    return response


def get_topic(message: Message) -> int | None:
    """
    Get topic id of message
    :param message: Message to get topic of
    :return: int or None if not present
    """
    if isinstance(message, (InlineCall, InlineMessage)):
        return message.form["top_msg_id"]

    if not isinstance(message, Message):
        return None

    reply_to = message.reply_to
    if isinstance(reply_to, MessageReplyHeader):
        if reply_to.forum_topic:
            return reply_to.reply_to_top_id or reply_to.reply_to_msg_id
        return None
    if isinstance(reply_to, InputReplyToMessage):
        return reply_to.top_msg_id
    return None


def mime_type(message: Message) -> str:
    """
    Get mime type of document in message
    :param message: Message with document
    :return: Mime type or empty string if not present
    """
    if not isinstance(message, Message) or not (media := message.media):
        return ""
    if isinstance(media, MessageMediaPhoto):
        return "image/jpeg"
    if isinstance(media, MessageMediaDocument):
        return getattr(media.document, "mime_type", None) or ""
    return getattr(media, "mime_type", None) or ""


async def get_message_link(
    message: Message,
    chat: Chat | Channel | None = None,
) -> str:
    """
    Get link to message
    :param message: Message to get link of
    :param chat: Chat, where message was sent
    :return: Link to message
    """
    if message.is_private:
        return (
            f"tg://openmessage?user_id={get_chat_id(message)}&message_id={message.id}"
        )

    if not chat and not (chat := message.chat):
        chat = await message.get_chat()

    topic_affix = (
        f"?topic={message.reply_to.reply_to_msg_id}"
        if getattr(message.reply_to, "forum_topic", False)
        else ""
    )

    return (
        f"https://t.me/{chat.username}/{message.id}{topic_affix}"
        if getattr(chat, "username", False)
        else f"https://t.me/c/{chat.id}/{message.id}{topic_affix}"
    )


def smart_split(
    text: str,
    entities: list[FormattingEntity],
    length: int = 4096,
    split_on: ListLike = ("\n", " "),
    min_length: int = 1,
) -> typing.Iterator[str]:
    """
    Split the message into smaller messages.
    A grapheme will never be broken. Entities will be displaced to match the right location. No inputs will be mutated.
    The end of each message except the last one is stripped of characters from [split_on]
    :param text: the plain text input
    :param entities: the entities
    :param length: the maximum length of a single message
    :param split_on: characters (or strings) which are preferred for a message break
    :param min_length: ignore any matches on [split_on] strings before this number of characters into each message
    :return: iterator, which returns strings

    :example:
        >>> utils.smart_split(
            *herokutl.extensions.html.parse(
                "<b>Hello, world!</b>"
            )
        )
        <<< ["<b>Hello, world!</b>"]
    """

    # Authored by @bsolute

    encoded = text.encode("utf-16le")
    sorted_entities = sorted(entities, key=lambda x: (x.offset, -x.length))
    n_ents = len(sorted_entities)
    ent_idx = 0
    active_carried = []
    base_utf16 = 0
    text_offset = 0
    bytes_offset = 0
    text_length = len(text)
    bytes_length = len(encoded)
    max_chunk_bytes = length * 2
    unparse = parser.unparse

    while text_offset < text_length:
        if bytes_offset + max_chunk_bytes >= bytes_length:
            if not active_carried and base_utf16 == 0:
                tail_entities = sorted_entities[ent_idx:]
            else:
                tail_entities = list(active_carried)
                if base_utf16 == 0:
                    tail_entities.extend(sorted_entities[ent_idx:])
                else:
                    for entity in sorted_entities[ent_idx:]:
                        if entity.offset + entity.length > base_utf16:
                            tail_entities.append(
                                _copy_tl(entity, offset=entity.offset - base_utf16)
                            )
                if active_carried:
                    tail_entities.sort(key=lambda x: (x.offset, -x.length))
            yield unparse(text[text_offset:], tail_entities)
            break

        codepoint_count = len(
            encoded[bytes_offset : bytes_offset + max_chunk_bytes].decode(
                "utf-16le",
                errors="ignore",
            )
        )

        search_start = text_offset + min_length
        search_end = text_offset + codepoint_count
        for search in split_on:
            search_index = text.rfind(search, search_start, search_end)
            if search_index != -1:
                break
        else:
            search_index = search_end

        import grapheme

        if text_offset == 0 or (
            ord(text[text_offset]) < 128 and text[text_offset - 1] != "\r"
        ):
            split_index = text_offset + grapheme.safe_split_index(
                text[text_offset : min(text_length, search_index + 32)],
                search_index - text_offset,
            )
        else:
            split_index = grapheme.safe_split_index(text, search_index)

        if split_index <= text_offset and not (
            split_index < text_length and text[split_index] in split_on
        ):
            # Guarantee forward progress when CRLF or an oversized grapheme
            # cluster prevents splitting at or before `search_index`
            split_index = max(text_offset + 1, search_end)

        current_text = text[text_offset:split_index]
        chunk_bytes = len(current_text.encode("utf-16le"))
        split_offset_utf16 = chunk_bytes // 2
        exclude = 0

        while (
            split_index + exclude < text_length
            and text[split_index + exclude] in split_on
        ):
            exclude += 1

        skip_utf16 = split_offset_utf16 + exclude
        current_entities = []
        next_carried = []
        needs_sort = bool(active_carried)

        for entity in active_carried:
            e_off = entity.offset
            e_end = e_off + entity.length
            if e_off < split_offset_utf16 and e_end > skip_utf16:
                current_entities.append(
                    _copy_tl(entity, length=split_offset_utf16 - e_off)
                )
                next_carried.append(
                    _copy_tl(entity, offset=0, length=e_end - skip_utf16)
                )
                needs_sort = True
            elif e_off < split_offset_utf16 < e_end:
                current_entities.append(
                    _copy_tl(entity, length=split_offset_utf16 - e_off)
                )
                needs_sort = True
            elif e_off < split_offset_utf16:
                current_entities.append(entity)
            elif e_end > skip_utf16 > e_off:
                next_carried.append(
                    _copy_tl(entity, offset=0, length=e_end - skip_utf16)
                )
            elif e_end > skip_utf16:
                next_carried.append(_copy_tl(entity, offset=e_off - skip_utf16))

        cutoff = base_utf16 + skip_utf16
        while ent_idx < n_ents:
            entity = sorted_entities[ent_idx]
            rel_off = entity.offset - base_utf16
            if rel_off >= skip_utf16:
                break
            ent_idx += 1
            rel_end = rel_off + entity.length
            if rel_off < split_offset_utf16 and rel_end > skip_utf16:
                current_entities.append(
                    _copy_tl(
                        entity,
                        offset=rel_off,
                        length=split_offset_utf16 - rel_off,
                    )
                )
                next_carried.append(
                    _copy_tl(entity, offset=0, length=rel_end - skip_utf16)
                )
                needs_sort = True
            elif rel_off < split_offset_utf16 < rel_end:
                current_entities.append(
                    _copy_tl(
                        entity,
                        offset=rel_off,
                        length=split_offset_utf16 - rel_off,
                    )
                )
                needs_sort = True
            elif rel_off < split_offset_utf16:
                current_entities.append(
                    entity if base_utf16 == 0 else _copy_tl(entity, offset=rel_off)
                )
            elif rel_end > skip_utf16 > rel_off:
                next_carried.append(
                    _copy_tl(entity, offset=0, length=rel_end - skip_utf16)
                )

        if needs_sort and len(current_entities) > 1:
            current_entities.sort(key=lambda x: (x.offset, -x.length))

        yield unparse(current_text, current_entities)

        active_carried = next_carried
        base_utf16 = cutoff
        text_offset = split_index + exclude
        bytes_offset += chunk_bytes


def array_sum(array: list[list[typing.Any]], /) -> list[typing.Any]:
    """
    Performs basic sum operation on array
    :param array: Array to sum
    :return: Sum of array
    """
    result = []
    for item in array:
        result += item

    return result


async def _send_rich_message(
    message: Message,
    html: typing.Any,
    *,
    reply_to: int | None = None,
    reply_markup=None,
    silent: bool | None = None,
):
    return await message.client.send_rich_message(
        message.peer_id,
        html,
        reply_to=reply_to,
        buttons=reply_markup,
        silent=silent,
    )


async def _edit_rich_message(
    message: Message,
    html: typing.Any,
    *,
    reply_markup=None,
):
    return await message.client.edit_rich_message(
        message.peer_id,
        message,
        html,
        buttons=reply_markup,
    )


async def _edit_inline_rich_message(
    message,
    rich_message: str,
    reply_markup=None,
):
    unit = getattr(message, "form", None) or {}
    caller = unit.get("caller")
    if caller is None:
        caller = unit.get("chat")
    if caller is None:
        caller = getattr(message, "chat_id", None)
    if (
        caller is not None
        and hasattr(message, "inline_manager")
        and not isinstance(message, BotInlineMessage)
    ):
        with contextlib.suppress(Exception):
            await message.delete()
        return await message.inline_manager.form(
            "",
            caller,
            reply_markup=reply_markup or [],
            rich_message=rich_message,
            reply_to=unit.get("top_msg_id"),
            silent=True,
            ttl=600,
        )
    rich_markup = (
        message.inline_manager.generate_markup(
            reply_markup, unit_id=getattr(message, "unit_id", None)
        )
        if reply_markup is not None
        else None
    )
    if isinstance(message, (InlineMessage, InlineCall)):
        await message.inline_manager.bot.edit_rich_message(
            rich_message,
            inline_message_id=message.inline_message_id,
            reply_markup=rich_markup,
        )
    else:
        await message.inline_manager.bot.edit_rich_message(
            rich_message,
            chat_id=message.chat_id,
            message_id=message.message_id,
            reply_markup=rich_markup,
        )
    return message


async def answer_with_media_fallback(message, *args, **kwargs):
    try:
        return await answer(message, *args, **kwargs)
    except RPCError as error:
        if not isinstance(error, WebpageMediaEmptyError) and getattr(
            error, "message", None
        ) != "RICH_MESSAGE_PHOTO_NO_MEDIA_FOUND":
            raise
        rich_message = kwargs.get("rich_message")
        if rich_message:
            without_images = re.sub(
                r"<img\b(?:[^>\"']|\"[^\"]*\"|'[^']*')*>",
                "",
                rich_message,
                flags=re.IGNORECASE,
            )
            if without_images == rich_message:
                raise
            kwargs["rich_message"] = without_images
        elif not kwargs.get("file"):
            raise
        kwargs.pop("file", None)
        kwargs.pop("invert_media", None)
        kwargs["link_preview"] = False
    return await answer(message, *args, **kwargs)


async def answer(
    message: Message | InlineCall | InlineMessage,
    response: str = "",
    *,
    reply_markup: HerokuReplyMarkup | None = None,
    rich_message: str | None = None,
    rich: bool = False,
    **kwargs,
) -> InlineCall | InlineMessage | Message:
    """
    Use this to give the response to a command
    :param message: Message to answer to. Can be a tl message or heroku inline object
    :param response: Response to send
    :param reply_markup: Reply markup to send. If specified, inline form will be used
    :return: Message or inline object

    :example:
        >>> await utils.answer(message, "Hello world!")
        >>> await utils.answer(
            message,
            "https://some-url.com/photo.jpg",
            caption="Hello, this is your photo!",
            asfile=True,
        )
        >>> await utils.answer(
            message,
            "Hello world!",
            reply_markup={"text": "Hello!", "data": "world"},
            silent=True,
            disable_security=True,
        )
    """
    # Compatibility with FTG\GeekTG

    if isinstance(message, list) and message:
        message = message[0]

    if rich and rich_message is None:
        if not isinstance(response, str):
            raise TypeError("response must be a string when rich=True")
        rich_message = response

    if rich_message is not None:
        rich_filter = getattr(message, "_heroku_grep_rich", None)
        if callable(rich_filter):
            rich_message = rich_filter(rich_message)

        # Bot-sent rich content cannot carry custom emoji without premium,
        # so degrade the tags to tg://emoji links, as plain responses do.
        rich_message = replace_tg_emoji_tags(
            rich_message,
            _emoji_links_target(message),
        )

        if isinstance(
            message,
            (InlineMessage, InlineCall, BotInlineMessage, BotInlineCall),
        ):
            return await _edit_inline_rich_message(
                message,
                rich_message,
                reply_markup=reply_markup,
            )

        if reply_markup or not getattr(
            getattr(message.client, "heroku_me", None), "premium", False
        ):
            inline = message.client.loader.inline
            form_kwargs = {
                key: kwargs[key]
                for key in (
                    "force_me", "always_allow", "manual_security",
                    "disable_security", "on_unload",
                )
                if key in kwargs
            }
            return await inline.form(
                text=response or "Rich message",
                message=message if message.out else get_chat_id(message),
                rich_message=rich_message,
                reply_markup=inline._normalize_markup(reply_markup)
                if reply_markup else [],
                reply_to=kwargs.get("reply_to")
                or getattr(message, "reply_to_msg_id", None)
                or get_topic(message),
                silent=kwargs.get("silent", True),
                ttl=kwargs.get("ttl", 600),
                **form_kwargs,
            )

        edit = message.out and not message.via_bot_id and not message.fwd_from
        if edit:
            return await _edit_rich_message(
                message,
                rich_message,
                reply_markup=reply_markup,
            )

        return await _send_rich_message(
            message,
            rich_message,
            reply_to=kwargs.pop("reply_to", None)
            or getattr(message, "reply_to_msg_id", None)
            or get_topic(message),
            reply_markup=reply_markup,
            silent=kwargs.pop("silent", None),
        )

    if reply_markup is not None:
        if not isinstance(reply_markup, (list, dict)):
            raise ValueError("reply_markup must be a list or dict")

        if reply_markup:
            kwargs.pop("message", None)
            kwargs.pop("parse_mode", None)
            if isinstance(message, (InlineMessage, InlineCall, BotInlineCall)):
                await message.edit(response, reply_markup, **kwargs)
                return

            reply_markup = message.client.loader.inline._normalize_markup(reply_markup)
            result = await message.client.loader.inline.form(
                response,
                message=message if message.out else get_chat_id(message),
                reply_markup=reply_markup,
                **kwargs,
            )
            return result

    if isinstance(message, (InlineMessage, InlineCall, BotInlineCall)):
        await message.edit(response)
        return message

    kwargs.setdefault("link_preview", False)

    edit = message.out and not message.via_bot_id and not message.fwd_from
    match True:
        case _ if not edit:
            kwargs.setdefault(
                "reply_to",
                getattr(message, "reply_to_msg_id", None),
            )
        case _ if "reply_to" in kwargs:
            kwargs.pop("reply_to")

    asfile = kwargs.pop("asfile", False)

    if isinstance(response, str) and not asfile:
        raw_parse_mode = kwargs.pop("parse_mode", ())
        parse_mode = herokutl.utils.sanitize_parse_mode(
            message.client.parse_mode if raw_parse_mode == () else raw_parse_mode
        )
        formatting_entities = kwargs.get("formatting_entities")
        if formatting_entities is not None:
            text, entities = response, formatting_entities
        else:
            if should_replace_tg_emoji_tags(parse_mode):
                response = replace_tg_emoji_tags(response, message)
            text, entities = (
                parse_mode.parse(response) if parse_mode else (response, [])
            )

        if len(text) >= 4096 and not hasattr(message, "heroku_grepped"):
            try:
                if not message.client.loader.inline.init_complete:
                    raise

                strings = list(smart_split(text, entities, 4096))

                if len(strings) > 10:
                    raise

                list_ = await message.client.loader.inline.list(
                    message=message,
                    strings=strings,
                )

                if not list_:
                    raise

                return list_
            except Exception:
                file = io.BytesIO(text.encode("utf-8"))
                file.name = "command_result.txt"

                result = await message.client.send_file(
                    message.peer_id,
                    file,
                    caption=message.client.loader.lookup("translations").strings(
                        "too_long"
                    ),
                    reply_to=kwargs.get("reply_to") or get_topic(message),
                )

                if message.out:
                    await message.delete()

                return result

        if edit:
            result = await message.edit(
                text,
                parse_mode=lambda t: (t, entities),
                **kwargs,
            )
        else:
            file = kwargs.pop("file", None)
            invert_media = kwargs.pop("invert_media", False)

            if file is not None and invert_media:
                reply_to = kwargs.pop("reply_to", None)

                sent = await message.respond(
                    text,
                    parse_mode=lambda t: (t, entities),
                    reply_to=reply_to,
                    **kwargs,
                )

                result = await sent.edit(
                    text,
                    file=file,
                    parse_mode=lambda t: (t, entities),
                    invert_media=True,
                    **{k: v for k, v in kwargs.items() if k != "reply_to"},
                )
            elif file is not None:
                reply_to = kwargs.pop(
                    "reply_to",
                    getattr(message, "reply_to_msg_id", get_topic(message)),
                )
                result = await message.client.send_file(
                    message.peer_id,
                    file,
                    caption=text,
                    parse_mode=lambda t: (t, entities),
                    reply_to=reply_to,
                    **kwargs,
                )
                if message.out:
                    await message.delete()
            else:
                result = await message.respond(
                    text,
                    parse_mode=lambda t: (t, entities),
                    **kwargs,
                )
    elif isinstance(response, Message):
        if message.media is None and (
            response.media is None
            or isinstance(
                response.media,
                (MessageMediaWebPage, MessageMediaPhoto, MessageMediaDocument),
            )
        ):
            result = await message.edit(
                response.message,
                file=response.media,
                parse_mode=lambda t: (t, response.entities or []),
                link_preview=isinstance(response.media, MessageMediaWebPage),
            )
        else:
            result = await message.respond(response, **kwargs)
    else:
        if isinstance(response, bytes):
            response = io.BytesIO(response)
        elif isinstance(response, str):
            response = io.BytesIO(response.encode("utf-8"))

        if name := kwargs.pop("filename", None):
            response.name = name

        if message.media is not None and edit:
            result = await message.edit(file=response, **kwargs)
        else:
            kwargs.setdefault(
                "reply_to",
                getattr(message, "reply_to_msg_id", get_topic(message)),
            )
            result = await message.client.send_file(message.peer_id, response, **kwargs)
            if message.out:
                await message.delete()

    return result


async def answer_file(
    message: Message | InlineCall | InlineMessage,
    file: str | bytes | io.IOBase | InputDocument,
    caption: str | None = None,
    **kwargs,
):
    """
    Use this to answer a message with a document
    :param message: Message to answer
    :param file: File to send - url, path or bytes
    :param caption: Caption to send
    :param kwargs: Extra kwargs to pass to `send_file`
    :return: Sent message

    :example:
        >>> await utils.answer_file(message, "test.txt")
        >>> await utils.answer_file(
            message,
            "https://mods.hikariatama.ru/badges/artai.jpg",
            "This is the cool module, check it out!",
        )
    """
    if isinstance(message, (InlineCall, InlineMessage)):
        message = message.form["caller"]

    if topic := get_topic(message):
        kwargs.setdefault("reply_to", topic)

    try:
        response = await message.client.send_file(
            message.peer_id,
            file,
            caption=caption,
            **kwargs,
        )
    except Exception:
        if caption:
            logger.warning(
                "Failed to send file, sending plain text instead", exc_info=True
            )
            return await answer(message, caption, **kwargs)

        raise

    with contextlib.suppress(Exception):
        await message.delete()

    return response


def censor(
    obj: typing.Any,
    to_censor: typing.Iterable[str] | None = None,
    replace_with: str = "redacted_{count}_chars",
):
    """
    May modify the original object, but don't rely on it
    :param obj: Object to censor, preferrably telethon
    :param to_censor: Iterable of strings to censor
    :param replace_with: String to replace with, {count} will be replaced with the number of characters
    :return: Censored object
    """
    if to_censor is None:
        to_censor = ["phone"]

    for k, v in vars(obj).items():
        if k in to_censor:
            setattr(obj, k, replace_with.format(count=len(v)))
        elif k[0] != "_" and hasattr(v, "__dict__"):
            setattr(obj, k, censor(v, to_censor, replace_with))

    return obj


_TRIVIALLY_SERIALIZABLE = frozenset({str, int, float, bool, type(None)})


def is_serializable(x: typing.Any, /) -> bool:
    """
    Checks if object is JSON-serializable
    :param x: Object to check
    :return: True if object is JSON-serializable, False otherwise
    """
    # Exact trivial types are always JSON-serializable; this skips a
    # full serialization of the (always-string) owner/key on every
    # Database.set call
    t = type(x)
    if t in _TRIVIALLY_SERIALIZABLE:
        return True

    if t is dict or t is list or t is tuple:
        active = {id(x)}
        stack = [
            (id(x), True, iter(x.items()))
            if t is dict
            else (id(x), False, iter(x))
        ]
        fallback = False
        while stack:
            obj_id, is_dict, iterator = stack[-1]
            try:
                item = next(iterator)
            except StopIteration:
                stack.pop()
                active.remove(obj_id)
                continue

            if is_dict:
                k, v = item
                if type(k) not in _TRIVIALLY_SERIALIZABLE:
                    fallback = True
                    break
            else:
                v = item

            vt = type(v)
            if vt in _TRIVIALLY_SERIALIZABLE:
                continue
            if vt is dict:
                vid = id(v)
                if vid in active:
                    return False
                active.add(vid)
                stack.append((vid, True, iter(v.items())))
            elif vt is list or vt is tuple:
                vid = id(v)
                if vid in active:
                    return False
                active.add(vid)
                stack.append((vid, False, iter(v)))
            else:
                fallback = True
                break

        if not fallback:
            return True

    try:
        json.dumps(x)
        return True
    except Exception:
        return False


_EXTRACT_URL_RE = re.compile(r"https?://[^\s]+")


def extract_urls(text: str) -> list[str]:
    """
    Extract all URLs from text
    :param text: Text to extract URLs from
    :return: List of URLs
    """
    return _EXTRACT_URL_RE.findall(text)


def has_media(message: Message) -> bool:
    """
    Check if message contains media
    :param message: Message to check
    :return: True if message has media, False otherwise
    """
    return isinstance(
        message.media, (MessageMediaPhoto, MessageMediaDocument, MessageMediaWebPage)
    )
