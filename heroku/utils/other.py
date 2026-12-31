# ©️ Codrago, 2024-2030
# This file is a part of Heroku Userbot
# 🌐 https://github.com/coddrago/Heroku
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

import asyncio
import atexit as _atexit
import contextlib
import functools
import logging
import secrets
import signal
import sys
import time
import typing
import warnings

import herokutl
from herokutl import hints
from herokutl.tl.functions.channels import (
    EditAdminRequest,
    InviteToChannelRequest,
)
from herokutl.tl.types import (
    ChannelParticipantAdmin,
    ChannelParticipantCreator,
    ChatAdminRights,
)

from ..tl_cache import CustomTelegramClient
from ..types import ListLike

parser = herokutl.utils.sanitize_parse_mode("html")
logger = logging.getLogger(__name__)


def ensure_child_watcher():
    """Ensure the active asyncio policy can spawn subprocesses."""
    if sys.platform == "win32" or sys.version_info >= (3, 14):
        return

    with warnings.catch_warnings():
        # get_child_watcher() is deprecated on 3.12/3.13; we use it knowingly.
        warnings.simplefilter("ignore", DeprecationWarning)
        try:
            asyncio.get_event_loop_policy().get_child_watcher()
            return
        except NotImplementedError:
            pass

        asyncio.set_event_loop_policy(asyncio.DefaultEventLoopPolicy())
        with contextlib.suppress(RuntimeError):
            asyncio.set_event_loop(asyncio.get_running_loop())

custom_placeholders = {}


def rand(size: int, /) -> str:
    """
    Return random string of len `size`
    :param size: Length of string
    :return: Random string
    """
    return "".join(
        [secrets.choice("abcdefghijklmnopqrstuvwxyz1234567890") for _ in range(size)]
    )


_VERIFIED_INLINE_INVITES_TTL = 300.0
_VERIFIED_INLINE_INVITES_MAX = 256
_verified_inline_invites: dict[tuple[int, int, int], float] = {}


def _normalize_invite_peer_id(peer: typing.Any) -> int:
    raw_id = None
    if isinstance(peer, int) and not isinstance(peer, bool):
        raw_id = peer
    else:
        for attr in ("channel_id", "chat_id", "user_id", "id"):
            val = getattr(peer, attr, None)
            if isinstance(val, int) and not isinstance(val, bool) and val:
                raw_id = val
                break
    if not raw_id:
        return 0
    text = str(raw_id)
    if text.startswith("-100") and len(text) > 4:
        return int(text[4:])
    return abs(raw_id)


async def invite_inline_bot(
    client: CustomTelegramClient,
    peer: hints.EntityLike,
    *,
    force: bool = False,
) -> None:
    """
    Invites inline bot to a chat
    :param client: Client to use
    :param peer: Peer to invite bot to
    :param force: Bypass recent verification cache
    :return: None
    :raise RuntimeError: If error occurred while inviting bot
    """

    inline = getattr(getattr(client, "loader", None), "inline", None)
    bot_id = getattr(inline, "bot_id", None)
    if not bot_id:
        return

    tg_id = getattr(client, "tg_id", 0) or 0
    peer_id = _normalize_invite_peer_id(peer)
    cache_key = (tg_id, peer_id, bot_id) if (tg_id and peer_id and bot_id) else None
    now = time.monotonic()
    if cache_key is not None and not force:
        cached_at = _verified_inline_invites.get(cache_key)
        if cached_at is not None:
            if now - cached_at < _VERIFIED_INLINE_INVITES_TTL:
                return
            _verified_inline_invites.pop(cache_key, None)

    participants = await client.get_participants(peer, limit=100)
    bot_participant = next(
        (participant for participant in participants if participant.id == bot_id),
        None,
    )
    invited = False
    if bot_participant is None:
        try:
            await client(InviteToChannelRequest(peer, [bot_id]))
        except Exception as e:
            raise RuntimeError(
                "Can't invite inline bot to the asset chat, "
                f"which is required by module: {e}"
            ) from e
        invited = True

    participant_info = getattr(bot_participant, "participant", None)
    already_admin = not invited and (
        isinstance(participant_info, ChannelParticipantCreator)
        or (
            isinstance(participant_info, ChannelParticipantAdmin)
            and bool(
                getattr(
                    getattr(participant_info, "admin_rights", None),
                    "ban_users",
                    False,
                )
            )
        )
    )

    promoted_ok = already_admin
    if not already_admin:
        try:
            await client(
                EditAdminRequest(
                    channel=peer,
                    user_id=bot_id,
                    admin_rights=ChatAdminRights(ban_users=True),
                    rank="Ratko",
                )
            )
            promoted_ok = True
        except Exception:
            promoted_ok = False

    if promoted_ok and cache_key is not None:
        recorded_at = time.monotonic()
        if len(_verified_inline_invites) >= _VERIFIED_INLINE_INVITES_MAX:
            expired = [
                k
                for k, ts in _verified_inline_invites.items()
                if recorded_at - ts >= _VERIFIED_INLINE_INVITES_TTL
            ]
            for k in expired:
                _verified_inline_invites.pop(k, None)
            while len(_verified_inline_invites) >= _VERIFIED_INLINE_INVITES_MAX:
                oldest_key = min(
                    _verified_inline_invites,
                    key=_verified_inline_invites.__getitem__,
                )
                _verified_inline_invites.pop(oldest_key, None)
        _verified_inline_invites[cache_key] = recorded_at


def run_sync(func, *args, **kwargs):
    """
    Run a non-async function in a new thread and return an awaitable
    :param func: Sync-only function to execute
    :return: Awaitable coroutine
    """
    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        loop = asyncio.get_event_loop()
    return loop.run_in_executor(
        None,
        functools.partial(func, *args, **kwargs),
    )


def run_async(loop: asyncio.AbstractEventLoop, coro: typing.Awaitable) -> typing.Any:
    """
    Run an async function as a non-async function, blocking till it's done
    :param loop: Event loop to run the coroutine in
    :param coro: Coroutine to run
    :return: Result of the coroutine
    """
    return asyncio.run_coroutine_threadsafe(coro, loop).result()


def merge(
    a: dict,
    b: dict,
    /,
    *,
    deep: bool = True,
) -> dict:
    """
    Merge with replace dictionary a to dictionary b
    :param a: Dictionary to merge
    :param b: Dictionary to merge to
    :return: Merged dictionary
    """
    for key, a_value in a.items():
        b_value = b.get(key)

        match (
            key not in b,
            isinstance(a_value, dict) and isinstance(b_value, dict) and deep,
            isinstance(a_value, list) and isinstance(b_value, list),
        ):
            case (True, _, _):
                b[key] = a_value
            case (False, True, _):
                b[key] = merge(a_value, b_value, deep=deep)
            case (False, False, True):
                b[key] = list(dict.fromkeys(b_value + a_value))
            case _:
                b[key] = a_value

    return b


def chunks(_list: ListLike, n: int, /) -> list[list[typing.Any]]:
    """
    Split provided `_list` into chunks of `n`
    :param _list: List to split
    :param n: Chunk size
    :return: List of chunks
    """
    return [_list[i : i + n] for i in range(0, len(_list), n)]


def atexit(
    func: typing.Callable,
    use_signal: int | None = None,
    *args,
    **kwargs,
) -> None:
    """
    Calls function on exit
    :param func: Function to call
    :param use_signal: If passed, `signal` will be used instead of `atexit`
    :param args: Arguments to pass to function
    :param kwargs: Keyword arguments to pass to function
    :return: None
    """
    if use_signal:
        signal.signal(use_signal, lambda *_: func(*args, **kwargs))
        return

    _atexit.register(functools.partial(func, *args, **kwargs))


def _copy_tl(o, **kwargs):
    from .rich import _raw_wire_context

    with _raw_wire_context(o):
        raw = o.to_dict()
        d = {
            key: getattr(o, key, val)
            for key, val in raw.items()
            if key != "_"
        }
    d.update(kwargs)
    return o.__class__(**d)


def format_file_size(size_bytes: int) -> str:
    """
    Format file size in bytes to human-readable format
    :param size_bytes: Size in bytes
    :return: Formatted string (e.g., '1.5 MB')
    """
    if size_bytes <= 0:
        return "0 B"
    size_names = ["B", "KB", "MB", "GB", "TB"]
    i = 0
    size = float(size_bytes)
    while size >= 1024 and i < len(size_names) - 1:
        size /= 1024.0
        i += 1
    return f"{size:.1f} {size_names[i]}"


def is_url(string: str) -> bool:
    """
    Check if string is a valid URL
    :param string: String to check
    :return: True if valid URL, False otherwise
    """
    import re

    url_pattern = re.compile(
        r"^https?://"  # http:// or https://
        r"(?:(?:[A-Z0-9](?:[A-Z0-9-]{0,61}[A-Z0-9])?\.)+[A-Z]{2,6}\.?|"  # domain...
        r"localhost|"  # localhost...
        r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})"  # ...or ip
        r"(?::\d+)?"  # optional port
        r"(?:/?|[/?]\S+)$",
        re.IGNORECASE,
    )
    return url_pattern.match(string) is not None


def get_iso_time() -> str:
    """
    Get current time in ISO format
    :return: ISO formatted time string
    """
    from datetime import datetime, timezone

    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def safe_getattr(obj, attr, default=None):
    """
    Safely get attribute from object, returning default if not found
    :param obj: Object to get attribute from
    :param attr: Attribute name
    :param default: Default value if attribute not found
    :return: Attribute value or default
    """
    try:
        return getattr(obj, attr, default)
    except AttributeError:
        return default
