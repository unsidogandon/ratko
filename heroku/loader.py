"""Registers modules"""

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
import builtins
import contextlib
import contextvars
import copy
import importlib
import importlib.machinery
import importlib.util
import inspect
import io
import logging
import os
import re
import sys
import tokenize
import typing
from functools import partial, wraps
from operator import attrgetter
from pathlib import Path
from types import FunctionType
from uuid import uuid4

from herokutl.tl.tlobject import TLObject

from . import main, security, utils, validators
from .database import Database
from .inline.core import BotUpdateType, InlineManager
from .translations import Strings, Translator
from .types import (
    Command,
    ConfigCategory,
    ConfigValue,
    CoreOverwriteError,
    CoreUnloadError,
    InlineDownError,
    InlineMessage,
    JSONSerializable,
    Library,
    LibraryConfig,
    LoadError,
    Module,
    ModuleConfig,
    SelfSuspend,
    SelfUnload,
    StopLoop,
    StringLoader,
    get_callback_handlers,
    get_commands,
    get_inline_handlers,
)

if typing.TYPE_CHECKING:
    from .tl_cache import CustomTelegramClient

__all__ = [
    "Modules",
    "InfiniteLoop",
    "Command",
    "CoreOverwriteError",
    "CoreUnloadError",
    "InlineDownError",
    "InlineMessage",
    "JSONSerializable",
    "Library",
    "LibraryConfig",
    "LoadError",
    "Module",
    "SelfSuspend",
    "SelfUnload",
    "StopLoop",
    "StringLoader",
    "get_commands",
    "get_inline_handlers",
    "get_callback_handlers",
    "validators",
    "Database",
    "InlineManager",
    "Strings",
    "Translator",
    "ConfigCategory",
    "ConfigValue",
    "ModuleConfig",
    "owner",
    "group_owner",
    "group_admin_add_admins",
    "group_admin_change_info",
    "group_admin_ban_users",
    "group_admin_delete_messages",
    "group_admin_pin_messages",
    "group_admin_invite_users",
    "group_admin",
    "group_member",
    "pm",
    "unrestricted",
    "inline_everyone",
    "loop",
    "need_update",
    "parse_pip_requirements",
    "resolve_missing_requirement",
]

logger = logging.getLogger(__name__)

owner = security.owner

# deprecated
sudo = security.sudo
support = security.support
# /deprecated

group_owner = security.group_owner
group_admin_add_admins = security.group_admin_add_admins
group_admin_change_info = security.group_admin_change_info
group_admin_ban_users = security.group_admin_ban_users
group_admin_delete_messages = security.group_admin_delete_messages
group_admin_pin_messages = security.group_admin_pin_messages
group_admin_invite_users = security.group_admin_invite_users
group_admin = security.group_admin
group_member = security.group_member
pm = security.pm
unrestricted = security.unrestricted
inline_everyone = security.inline_everyone


async def stop_placeholder() -> bool:
    return True


class Placeholder:
    """Placeholder"""


VALID_PIP_PACKAGES = re.compile(
    r"^#[ \t]*requires:[ \t]*((?:{url})(?:[ \t]+{url})*)[ \t\r]*$".format(
        url=r"[-[\]_.~:/?#@!$&'()*+,;%<=>a-zA-Z0-9]+"
    ),
    re.MULTILINE | re.IGNORECASE,
)

VALID_APT_PACKAGES = re.compile(
    r"^\s*# ?packages:(?: ?)((?:{url} )*(?:{url}))\s*$".format(
        url=r"[-[\]_.~:/?#@!$&'()*+,;%<=>a-zA-Z0-9]+"
    ),
    re.MULTILINE,
)


def _callable_accepts_kwarg(func: typing.Any, kwarg: str) -> bool:
    side_effect = getattr(func, "side_effect", None)
    wraps_target = getattr(func, "_mock_wraps", None)
    if callable(side_effect) and not (
        isinstance(side_effect, type) and issubclass(side_effect, BaseException)
    ):
        target = side_effect
    elif callable(wraps_target):
        target = wraps_target
    elif type(func).__module__.startswith("unittest.mock"):
        return True
    else:
        target = func

    try:
        params = inspect.signature(target).parameters.values()
    except (TypeError, ValueError):
        return False

    return any(
        param.kind == inspect.Parameter.VAR_KEYWORD
        or (
            param.name == kwarg
            and param.kind
            in (
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
                inspect.Parameter.KEYWORD_ONLY,
            )
        )
        for param in params
    )


def parse_pip_requirements(doc: str) -> list[str]:
    if isinstance(doc, bytes):
        doc = doc.decode("utf-8", errors="ignore")
    if not isinstance(doc, str) or not doc:
        return []

    doc = doc.lstrip("\ufeff")

    def _strip_inline_comment(text: str) -> str:
        return re.sub(r"[ \t]+#.*$", "", text).rstrip("\r\n")

    def _normalize_pep508_spacing(payload: str) -> str:
        payload = _strip_inline_comment(payload).strip()
        if not payload:
            return ""
        payload = re.sub(
            r"\[([^\]]*)\]",
            lambda m: "[" + re.sub(r"[ \t]+", "", m.group(1)) + "]",
            payload,
        )
        payload = re.sub(
            r"[ \t]*,[ \t]*(===|==|!=|<=|>=|~=|<|>)",
            r",\1",
            payload,
        )
        payload = re.sub(
            r"[ \t]*(===|==|!=|<=|>=|~=|<|>)[ \t]*",
            r"\1",
            payload,
        )
        return payload

    def _split_token(token: str) -> list[str]:
        token = token.strip().rstrip(",")
        if not token:
            return []
        parts: list[str] = []
        buf: list[str] = []
        bracket_depth = 0
        length = len(token)
        for idx, ch in enumerate(token):
            if ch == "[":
                bracket_depth += 1
                buf.append(ch)
            elif ch == "]":
                if bracket_depth > 0:
                    bracket_depth -= 1
                buf.append(ch)
            elif ch == "," and bracket_depth == 0:
                next_ch = token[idx + 1] if idx + 1 < length else ""
                if next_ch in "<>=!~":
                    buf.append(ch)
                else:
                    part = "".join(buf).strip()
                    if part:
                        parts.append(part)
                    buf = []
            else:
                buf.append(ch)
        tail = "".join(buf).strip()
        if tail:
            parts.append(tail)
        return parts

    comments: list[str] = []
    try:
        for tok in tokenize.generate_tokens(io.StringIO(doc).readline):
            if tok.type == tokenize.COMMENT and tok.start[1] == 0:
                comments.append(_strip_inline_comment(tok.string))
    except (tokenize.TokenError, IndentationError) as exc:
        if not comments and "multi-line string" not in str(exc):
            for line in doc.splitlines():
                if line.startswith("#"):
                    comments.append(_strip_inline_comment(line))

    if not comments:
        return []

    comment_doc = "\n".join(comments)
    pattern = VALID_PIP_PACKAGES
    if hasattr(pattern, "finditer"):
        matches = pattern.finditer(comment_doc)
    else:
        match = pattern.search(comment_doc)
        matches = (match,) if match else ()

    requirements: list[str] = []
    seen: set[str] = set()
    for match in matches:
        if not match:
            continue
        payload = match.group(1) if hasattr(match, "group") else match[1]
        payload = _normalize_pep508_spacing(payload)
        if not payload:
            continue
        for raw_token in payload.split():
            for token in _split_token(raw_token):
                if not token or token.startswith(("-", "_", ".", "<", ">", "=", "!", "~")):
                    continue
                if token not in seen:
                    seen.add(token)
                    requirements.append(token)
    return requirements

IMPORT_PIP_ALIASES = {
    "sklearn": "scikit-learn",
    "pil": "Pillow",
    "herokutl": "herokutl",
    "markdown_it": "markdown-it-py",
    "yaml": "PyYAML",
    "cv2": "opencv-python",
    "dateutil": "python-dateutil",
    "dotenv": "python-dotenv",
    "jwt": "PyJWT",
    "git": "GitPython",
    "bs4": "beautifulsoup4",
}

INTERNAL_IMPORT_PACKAGES = frozenset(
    {"heroku", "herokutl", "hikka", "hikkatl", "telethon"}
)


def resolve_missing_requirement(exc: ImportError) -> str | None:
    if not isinstance(exc, ModuleNotFoundError):
        return None

    exc_name = getattr(exc, "name", None) or ""
    top_pkg = exc_name.split(".", 1)[0]
    if not top_pkg or top_pkg.lower() in INTERNAL_IMPORT_PACKAGES:
        return None

    if "." in exc_name:
        try:
            top_installed = importlib.util.find_spec(top_pkg) is not None
        except (ImportError, ValueError):
            top_installed = False
        if top_installed:
            return None

    req_name = IMPORT_PIP_ALIASES.get(
        exc_name.lower(),
        IMPORT_PIP_ALIASES.get(top_pkg.lower(), top_pkg),
    )
    return req_name or None

USER_INSTALL = "PIP_TARGET" not in os.environ and "VIRTUAL_ENV" not in os.environ

native_import = builtins.__import__
_IMPORT_DEPTH = contextvars.ContextVar("_IMPORT_DEPTH", default=0)
_MAX_IMPORT_DEPTH = 80


_REWRITE_IMPORT_PREFIXES = ("telethon", "hikkatl", "hikka")
_GET_NAME = attrgetter("name")


def patched_import(name: str, *args, **kwargs):
    if not name.startswith(_REWRITE_IMPORT_PREFIXES):
        return native_import(name, *args, **kwargs)
    level = args[3] if len(args) >= 4 else kwargs.get("level", 0)
    if level != 0:
        return native_import(name, *args, **kwargs)
    if name == "telethon" or name.startswith("telethon."):
        target = "herokutl" + name[8:]
    elif name == "hikkatl" or name.startswith("hikkatl."):
        target = "herokutl" + name[7:]
    elif name == "hikka" or name.startswith("hikka."):
        target = "heroku" + name[5:]
    else:
        return native_import(name, *args, **kwargs)
    depth = _IMPORT_DEPTH.get()
    if depth > _MAX_IMPORT_DEPTH:
        return native_import(name, *args, **kwargs)
    token = _IMPORT_DEPTH.set(depth + 1)
    try:
        return native_import(target, *args, **kwargs)
    finally:
        _IMPORT_DEPTH.reset(token)


builtins.__import__ = patched_import


class InfiniteLoop:
    _task = None
    status = False
    module_instance = None  # Will be passed later

    def __init__(
        self,
        func: FunctionType,
        interval: int,
        autostart: bool,
        wait_before: bool,
        stop_clause: str | None,
    ):
        self.func = func
        self.interval = interval
        self._wait_before = wait_before
        self._stop_clause = stop_clause
        self.autostart = autostart
        self._wait_for_stop = asyncio.Event()
        self._stopping_tasks: set[asyncio.Task] = set()

    def _stop(self, task):
        stopping = self.__dict__.get("_stopping_tasks")
        if stopping is not None:
            stopping.discard(task)
        if self._task is task:
            self._task = None
            self.status = False
        if self._task is None and not stopping:
            self._wait_for_stop.set()
        if not task.cancelled():
            task.exception()

    def stop(self, *args, **kwargs):
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(  # noqa: F841
                self.module_instance.allmodules.client.tg_id
            )

        self.status = False
        current_task = asyncio.current_task()
        stopping = self.__dict__.setdefault("_stopping_tasks", set())
        task = self._task
        if task is not None:
            self._task = None
            if not task.done():
                stopping.add(task)

                def _on_stop_done(_task):
                    stopping.discard(_task)
                    if self._task is None and not stopping:
                        self._wait_for_stop.set()

                task.add_done_callback(_on_stop_done)
                if task is not current_task:
                    task.cancel()

        pending = [
            t for t in tuple(stopping) if not t.done() and t is not current_task
        ]
        if pending:

            async def _wait_pending():
                await asyncio.gather(*pending, return_exceptions=True)

            return asyncio.ensure_future(_wait_pending())

        if self._task is None and not stopping:
            self._wait_for_stop.set()
        return asyncio.ensure_future(stop_placeholder())

    def start(self, *args, **kwargs):
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(  # noqa: F841
                self.module_instance.allmodules.client.tg_id
            )

        if getattr(self.module_instance, "_unloading", False) is True:
            return

        if self._task is None:
            self._wait_for_stop.clear()
            self._task = asyncio.ensure_future(self.actual_loop(*args, **kwargs))
            self._task.add_done_callback(self._stop)

    async def actual_loop(self, *args, **kwargs):
        current_task = asyncio.current_task()

        # Wait for loader to set attribute
        while not self.module_instance:
            if self._task is not None and self._task is not current_task:
                return
            await asyncio.sleep(0.01)

        if (
            getattr(self.module_instance, "_unloading", False) is True
            or (self._task is not None and self._task is not current_task)
        ):
            if self._task is current_task:
                self.status = False
            return

        if isinstance(self._stop_clause, str) and self._stop_clause:
            self.module_instance.set(self._stop_clause, True)

        self.status = True

        while self.status and (
            self._task is None or self._task is current_task
        ):
            if getattr(self.module_instance, "_unloading", False) is True:
                break

            if self._wait_before:
                await asyncio.sleep(self.interval)

            if (
                not self.status
                or (self._task is not None and self._task is not current_task)
                or getattr(self.module_instance, "_unloading", False) is True
            ):
                break

            if (
                isinstance(self._stop_clause, str)
                and self._stop_clause
                and not self.module_instance.get(self._stop_clause, False)
            ):
                break

            try:
                await self.func(self.module_instance, *args, **kwargs)
            except StopLoop:
                break
            except Exception:
                logger.exception("Error running loop!")

            if (
                not self.status
                or (self._task is not None and self._task is not current_task)
                or getattr(self.module_instance, "_unloading", False) is True
            ):
                break

            if not self._wait_before:
                await asyncio.sleep(self.interval)

    def __del__(self):
        if self._task and not self._task.done():
            with contextlib.suppress(RuntimeError):
                self._task.cancel()


def loop(
    interval: int = 5,
    autostart: bool | None = False,
    wait_before: bool | None = False,
    stop_clause: str | None = None,
) -> FunctionType:
    """
    Create new infinite loop from class method
    :param interval: Loop iterations delay
    :param autostart: Start loop once module is loaded
    :param wait_before: Insert delay before actual iteration, rather than after
    :param stop_clause: Database key, based on which the loop will run.
                       This key will be set to `True` once loop is started,
                       and will stop after key resets to `False`
    :attr status: Boolean, describing whether the loop is running
    """

    def wrapped(func):
        return InfiniteLoop(func, interval, autostart, wait_before, stop_clause)

    return wrapped


MODULES_NAME = "modules"
ru_keys = 'ёйцукенгшщзхъфывапролджэячсмитьбю.Ё"№;%:?ЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ,'
en_keys = "`qwertyuiop[]asdfghjkl;'zxcvbnm,./~@#$%^&QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?"

BASE_DIR = (
    os.environ.get("RATKO_DATA_ROOT")
    or os.environ.get("HEROKU_DATA_ROOT")
    or (
        "/data"
        if "DOCKER" in os.environ
        else os.path.normpath(os.path.join(utils.get_base_dir(), ".."))
    )
)

LOADED_MODULES_DIR = os.path.join(BASE_DIR, "loaded_modules")
MODULES_LANGPACKS_DIR = os.path.join(LOADED_MODULES_DIR, "langpacks")
LOADED_MODULES_PATH = Path(LOADED_MODULES_DIR)
MODULES_LANGPACKS_PATH = Path(MODULES_LANGPACKS_DIR)
LOADED_MODULES_PATH.mkdir(parents=True, exist_ok=True)
MODULES_LANGPACKS_PATH.mkdir(parents=True, exist_ok=True)


def _iter_module_files(
    directory: str | Path,
    *,
    suffix: str = ".py",
    include: typing.Callable[[str], bool] | None = None,
) -> list[str]:
    with os.scandir(directory) as entries:
        return [
            entry.path
            for entry in entries
            if entry.is_file()
            and entry.name.endswith(suffix)
            and not entry.name.startswith("_")
            and (include(entry.name) if include else True)
        ]


def save_module_config(mod, *, discard: bool = False) -> bool:
    """Transfer pending settings to the DB, or discard stale values after restore."""
    if not discard and not getattr(mod, "_ratko_ready", True):
        return False
    config = getattr(mod, "config", None)
    if not isinstance(config, ModuleConfig):
        return False
    updates = {
        name: option.value
        for name, option in config._config.items()
        if hasattr(option, "_save_marker")
    }
    if not updates:
        return False
    if not discard:
        pointer = mod._lib_pointer if isinstance(mod, Library) else mod.pointer
        pointer("__config__", {}).update(updates)
    for name in updates:
        del config._config[name]._save_marker
    return not discard


def translatable_docstring(cls):
    """Decorator that makes triple-quote docstrings translatable"""

    @wraps(cls.config_complete)
    def config_complete(self, *args, **kwargs):
        def proccess_decorators(mark: str, obj: str):
            nonlocal self
            for attr in dir(func_):
                if (
                    attr.endswith("_doc")
                    and len(attr) == 6
                    and isinstance(getattr(func_, attr), str)
                ):
                    var = f"strings_{attr.split('_')[0]}"
                    if not hasattr(self, var):
                        setattr(self, var, {})

                    getattr(self, var).setdefault(f"{mark}{obj}", getattr(func_, attr))

        for command_, func_ in get_commands(cls).items():
            proccess_decorators("_cmd_doc_", command_)
            try:
                func_.__doc__ = self.strings[f"_cmd_doc_{command_}"]
            except AttributeError:
                func_.__func__.__doc__ = self.strings[f"_cmd_doc_{command_}"]

        for inline_handler_, func_ in get_inline_handlers(cls).items():
            proccess_decorators("_ihandle_doc_", inline_handler_)
            try:
                func_.__doc__ = self.strings[f"_ihandle_doc_{inline_handler_}"]
            except AttributeError:
                func_.__func__.__doc__ = self.strings[f"_ihandle_doc_{inline_handler_}"]

        self.__doc__ = self.strings["_cls_doc"]

        return (
            self.config_complete._old_(self, *args, **kwargs)
            if not kwargs.pop("reload_dynamic_translate", None)
            else True
        )

    config_complete._old_ = cls.config_complete
    cls.config_complete = config_complete

    for command_, func in get_commands(cls).items():
        cls.strings[f"_cmd_doc_{command_}"] = inspect.getdoc(func)

    for inline_handler_, func in get_inline_handlers(cls).items():
        cls.strings[f"_ihandle_doc_{inline_handler_}"] = inspect.getdoc(func)

    cls.strings["_cls_doc"] = inspect.getdoc(cls)

    return cls


tds = translatable_docstring  # Shorter name for modules to use


def ratelimit(func: Command) -> Command:
    """Decorator that causes ratelimiting for this command to be enforced more strictly"""
    func.ratelimit = True
    return func


def tag(*tags, **kwarg_tags):
    """
    Tag function (esp. watchers) with some tags
    Currently available tags:
        • `no_commands` - Ignore all userbot commands in watcher
        • `only_commands` - Capture only userbot commands in watcher
        • `out` - Capture only outgoing events
        • `in` - Capture only incoming events
        • `only_messages` - Capture only messages (not join events)
        • `editable` - Capture only messages, which can be edited (no forwards etc.)
        • `no_media` - Capture only messages without media and files
        • `only_media` - Capture only messages with media and files
        • `only_photos` - Capture only messages with photos
        • `only_videos` - Capture only messages with videos
        • `only_audios` - Capture only messages with audios
        • `only_docs` - Capture only messages with documents
        • `only_stickers` - Capture only messages with stickers
        • `only_inline` - Capture only messages with inline queries
        • `only_channels` - Capture only messages with channels
        • `only_groups` - Capture only messages with groups
        • `only_pm` - Capture only messages with private chats
        • `no_pm` - Exclude messages with private chats
        • `no_channels` - Exclude messages with channels
        • `no_groups` - Exclude messages with groups
        • `no_inline` - Exclude messages with inline queries
        • `no_stickers` - Exclude messages with stickers
        • `no_docs` - Exclude messages with documents
        • `no_audios` - Exclude messages with audios
        • `no_videos` - Exclude messages with videos
        • `no_photos` - Exclude messages with photos
        • `no_forwards` - Exclude forwarded messages
        • `no_reply` - Exclude messages with replies
        • `no_mention` - Exclude messages with mentions
        • `mention` - Capture only messages with mentions
        • `only_reply` - Capture only messages with replies
        • `only_forwards` - Capture only forwarded messages
        • `startswith` - Capture only messages that start with given text
        • `endswith` - Capture only messages that end with given text
        • `contains` - Capture only messages that contain given text
        • `regex` - Capture only messages that match given regex
        • `filter` - Capture only messages that pass given function
        • `from_id` - Capture only messages from given user
        • `chat_id` - Capture only messages from given chat
        • `thumb_url` - Works for inline command handlers. Will be shown in help
        • `alias` - Set single alias for a command
        • `aliases` - Set multiple aliases for a command

    Usage example:

    @loader.tag("no_commands", "out")
    @loader.tag("no_commands", out=True)
    @loader.tag(only_messages=True)
    @loader.tag("only_messages", "only_pm", regex=r"^[.] ?heroku$", from_id=659800858)

    💡 These tags can be used directly in `@loader.watcher`:
    @loader.watcher("no_commands", out=True)
    """

    def inner(func: Command) -> Command:
        for _tag in tags:
            setattr(func, _tag, True)

        for _tag, value in kwarg_tags.items():
            setattr(func, _tag, value)

        return func

    return inner


def _mark_method(mark: str, *args, **kwargs) -> typing.Callable[..., Command]:
    """
    Mark method as a method of a class
    """

    def decorator(func: Command) -> Command:
        setattr(func, mark, True)
        for arg in args:
            setattr(func, arg, True)

        for kwarg, value in kwargs.items():
            setattr(func, kwarg, value)

        return func

    return decorator


def command(*args, **kwargs):
    """
    Decorator that marks function as userbot command
    """
    return _mark_method("is_command", *args, **kwargs)


def debug_method(*args, **kwargs):
    """
    Decorator that marks function as IDM (Internal Debug Method)
    :param name: Name of the method
    """
    return _mark_method("is_debug_method", *args, **kwargs)


def inline_handler(*args, **kwargs):
    """
    Decorator that marks function as inline handler
    """
    return _mark_method("is_inline_handler", *args, **kwargs)


def watcher(*args, **kwargs):
    """
    Decorator that marks function as watcher
    """
    return _mark_method("is_watcher", *args, **kwargs)


def callback_handler(*args, **kwargs):
    """
    Decorator that marks function as callback handler
    """
    return _mark_method("is_callback_handler", *args, **kwargs)


def raw_handler(*updates: TLObject):
    """
    Decorator that marks function as raw telethon events handler
    Use it to prevent zombie-event-handlers, left by unloaded modules
    :param updates: Update(-s) to handle
    ⚠️ Do not try to simulate behavior of this decorator by yourself!
    ⚠️ This feature won't work, if you dynamically declare method with decorator!
    """

    def inner(func: Command) -> Command:
        func.is_raw_handler = True
        func.updates = updates
        func.id = uuid4().hex
        return func

    return inner


def need_update(*update_types: BotUpdateType):
    """
    Decorator that marks a method as a handler for Telegram Bot API update types
    The method will be registered in the inline bot's dispatcher when the module loads, and unregistered when the module unloads.
    """

    def inner(func: Command) -> Command:
        func.is_bot_update_handler = True
        func.bot_update_types = list(update_types)
        func.id = uuid4().hex
        return func

    return inner


class Modules:
    """Stores all registered modules"""

    def __init__(
        self,
        client: "CustomTelegramClient",  # type: ignore  # noqa: F821
        db: Database,
        allclients: list,
        translator: Translator,
    ):
        self.commands = {}
        self._command_handlers = {}
        self.inline_handlers = {}
        self.callback_handlers = {}
        self._inline_handler_owners: dict[str, Module] = {}
        self._callback_handler_owners: dict[str, Module] = {}
        self._last_unload_timed_out: list[str] = []
        self.aliases = {}
        self.modules: list["Module" | None] = []  # skipcq: PTC-W0052
        self.libraries = []
        self.watchers = []
        self._core_commands = []
        # alias.lower() -> command name, mirroring self.commands iteration
        # order; rebuilt whenever the command table changes
        self._alias_index: dict[str, str] = {}
        self._alias_handlers: dict[str, list[Command]] = {}
        # Set by register*/unregister* so _junk_collector rebuilds the
        # tables only when they were actually touched
        self._tables_dirty = False
        self.__approve = []
        self.allclients = allclients
        self.client = client
        self._db = db
        self.db = db
        self.translator = translator
        self.secure_boot = False
        self._ready_event: asyncio.Event | None = None
        self._registration_locks: dict[str, asyncio.Lock] = {}
        asyncio.ensure_future(self._junk_collector())
        self.inline = InlineManager(self.client, self._db, self)
        self.client.heroku_inline = self.inline

    async def _junk_collector(self):
        """
        Periodically reloads commands, inline handlers, callback handlers and watchers from loaded
        modules to prevent zombie handlers
        """
        sweeps = 0
        while True:
            await asyncio.sleep(30)
            sweeps += 1
            # Rebuild only when the tables were touched since the last
            # sweep, plus a periodic full sweep as a zombie-handler
            # safety net (~30 sweeps = 15 minutes). Formerly every sweep
            # did 4 full dir() walks per module regardless of changes
            if not self._tables_dirty and sweeps < 30:
                continue
            sweeps = 0
            self._tables_dirty = False
            commands = {}
            command_handlers = {}
            inline_handlers = {}
            callback_handlers = {}
            inline_handler_owners = {}
            callback_handler_owners = {}
            watchers = []
            for module in self.modules:
                if getattr(module, "_unloading", False) or not getattr(
                    module, "_ratko_ready", True
                ):
                    continue
                for name, handler in module.heroku_commands.items():
                    commands[name.lower()] = handler
                    command_handlers.setdefault(name.lower(), []).append(handler)
                for name, handler in module.heroku_inline_handlers.items():
                    key = name.lower()
                    inline_handlers[key] = handler
                    inline_handler_owners[key] = module
                for name, handler in module.heroku_callback_handlers.items():
                    key = name.lower()
                    callback_handlers[key] = handler
                    callback_handler_owners[key] = module
                watchers.extend(module.heroku_watchers.values())

            self.commands = commands
            self._command_handlers = command_handlers
            self.inline_handlers = inline_handlers
            self.callback_handlers = callback_handlers
            self._inline_handler_owners = inline_handler_owners
            self._callback_handler_owners = callback_handler_owners
            self.watchers = watchers
            self._rebuild_alias_index()
            self.inline._reset_reverse_lookup_cache()
            if hasattr(self, "_lookup_cache"):
                del self._lookup_cache

            logger.debug(
                (
                    "Reloaded %s commands,"
                    " %s inline handlers,"
                    " %s callback handlers and"
                    " %s watchers"
                ),
                len(self.commands),
                len(self.inline_handlers),
                len(self.callback_handlers),
                len(self.watchers),
            )

    async def register_all(
        self,
        mods: list[str] | None = None,
        no_external: bool = False,
    ) -> list[Module]:
        """Load all modules in the module directory"""
        external_mods = []

        if not mods:
            mods = _iter_module_files(os.path.join(utils.get_base_dir(), MODULES_NAME))

            self.secure_boot = self._db.get(__name__, "secure_boot", False)

            external_mods = (
                []
                if self.secure_boot or no_external
                else [
                    Path(mod).resolve()
                    for mod in _iter_module_files(
                        LOADED_MODULES_DIR,
                        include=lambda name: name.endswith(f"_{self.client.tg_id}.py"),
                    )
                ]
            )

        loaded = []
        loaded += await self._register_modules(mods)

        if not no_external:
            loaded += await self._register_modules(external_mods, "<file>")

        return loaded

    async def register_external(self) -> typing.List[Module]:
        """Load saved external modules for this account from disk."""
        if self.secure_boot is True:
            return []

        if not os.path.isdir(LOADED_MODULES_DIR):
            return []

        external_mods = [
            Path(mod).resolve()
            for mod in _iter_module_files(
                LOADED_MODULES_DIR,
                include=lambda name: name.endswith(f"_{self.client.tg_id}.py"),
            )
        ]
        if not external_mods:
            return []

        return await self._register_modules(
            external_mods,
            "<file>",
            skip_existing=True,
            configure_immediately=True,
        )

    async def init_external_modules(self, loaded: typing.List[Module]) -> None:
        """Configure (if needed) and ready newly registered external modules without touching core modules."""
        if not loaded:
            return

        configured: list[Module] = []
        for mod in loaded:
            if getattr(mod, "_unloading", False) or mod not in self.modules:
                continue
            if not getattr(mod, "_ratko_configured", False):
                try:
                    self.send_config_one(mod)
                except Exception:
                    logger.exception(
                        "Failed to configure external module %s, unloading", mod
                    )
                    if mod in self.modules:
                        self.modules.remove(mod)
                    if hasattr(self, "_lookup_cache"):
                        del self._lookup_cache
                    with contextlib.suppress(Exception):
                        await self._shutdown_module(mod, "unload")
                    continue
                mod._ratko_configured = True
            configured.append(mod)

        active = [
            mod
            for mod in configured
            if not getattr(mod, "_unloading", False) and mod in self.modules
        ]
        if not active:
            return

        await asyncio.gather(
            *(self.send_ready_one_wrapper(mod) for mod in active)
        )

    def _get_saved_module_origins(self) -> dict[str, str]:
        db = getattr(self, "_db", None)
        if db is None:
            return {}

        raw_origins = None
        if type(db) is dict:
            loader_section = db.get("LoaderMod")
            if isinstance(loader_section, dict):
                raw_origins = loader_section.get("loaded_modules", {})
        else:
            getter = getattr(db, "get", None)
            if callable(getter):
                try:
                    raw_origins = getter("LoaderMod", "loaded_modules", {})
                except Exception:
                    if isinstance(db, dict):
                        with contextlib.suppress(Exception):
                            loader_section = dict.get(db, "LoaderMod")
                            if isinstance(loader_section, dict):
                                raw_origins = loader_section.get("loaded_modules", {})
                    if raw_origins is None:
                        logger.warning(
                            "Failed to read LoaderMod.loaded_modules from database",
                            exc_info=True,
                        )
            elif isinstance(db, dict):
                with contextlib.suppress(Exception):
                    loader_section = dict.get(db, "LoaderMod")
                    if isinstance(loader_section, dict):
                        raw_origins = loader_section.get("loaded_modules", {})

        if not isinstance(raw_origins, dict):
            return {}

        return {
            key: value.strip()
            for key, value in raw_origins.items()
            if isinstance(key, str)
            and isinstance(value, str)
            and value.strip().lower().startswith(("http://", "https://"))
        }

    async def _register_modules(
        self,
        modules: list,
        origin: str = "<core>",
        skip_existing: bool = False,
        configure_immediately: bool = False,
    ) -> list[Module]:
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        loaded = []
        saved_origins = self._get_saved_module_origins() if origin == "<file>" else {}
        tg_id = getattr(getattr(self, "client", None), "tg_id", None)
        tg_id_suffix = f"_{tg_id}" if tg_id is not None else ""

        for mod in modules:
            # Yield to the event loop between modules: the loading is
            # otherwise fully synchronous and would block boot-time
            # background work (e.g. the inline bot client prewarm)
            # from making any network progress in parallel
            await asyncio.sleep(0)
            try:
                if skip_existing and not os.path.isfile(mod):
                    logger.debug(
                        "Skipping external module %s: file no longer exists", mod
                    )
                    continue

                mod_shortname = os.path.basename(mod).rsplit(".py", maxsplit=1)[0]
                if skip_existing:
                    expected_cls = (
                        mod_shortname.removesuffix(tg_id_suffix)
                        if tg_id_suffix
                        else mod_shortname
                    )
                    if any(
                        not getattr(m, "_unloading", False)
                        and m.__class__.__name__.lower() == expected_cls.lower()
                        for m in self.modules
                    ):
                        logger.debug(
                            "Skipping external module %s: %s is already loaded",
                            mod,
                            expected_cls,
                        )
                        continue

                module_name = f"{__package__}.{MODULES_NAME}.{mod_shortname}"
                user_friendly_origin = (
                    "<core {}>" if origin == "<core>" else "<file {}>"
                ).format(module_name)

                logger.debug("Loading %s from filesystem", module_name)

                # StringLoader takes bytes. Keep read_text's newline normalization;
                # register_module decodes and validates UTF-8 before execution.
                source = Path(mod).read_bytes()
                if b"\r" in source:
                    source = source.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
                spec = importlib.machinery.ModuleSpec(
                    module_name,
                    StringLoader(source, user_friendly_origin),
                    origin=user_friendly_origin,
                )

                if skip_existing:
                    ret = await self.register_module(
                        spec,
                        module_name,
                        origin,
                        skip_existing=True,
                        source_path=mod,
                    )
                else:
                    ret = await self.register_module(spec, module_name, origin)

                if ret is None:
                    continue

                if origin == "<file>" and saved_origins:
                    saved_url = saved_origins.get(ret.__class__.__name__)
                    if saved_url:
                        ret.__origin__ = saved_url

                if configure_immediately:
                    try:
                        self.send_config_one(ret)
                    except Exception:
                        logger.exception(
                            "Failed to configure external module %s, unloading", ret
                        )
                        if ret in self.modules:
                            self.modules.remove(ret)
                        if hasattr(self, "_lookup_cache"):
                            del self._lookup_cache
                        with contextlib.suppress(Exception):
                            await self._shutdown_module(ret, "unload")
                        continue
                    ret._ratko_configured = True

                loaded += [ret]

                logger.debug("Successfully loaded %s from filesystem", module_name)
            except Exception as e:
                logger.exception("Failed to load module %s due to %s:", mod, e)

        return loaded

    async def register_module(
        self,
        spec: importlib.machinery.ModuleSpec,
        module_name: str,
        origin: str = "<core>",
        save_fs: bool = False,
        install_requires: bool = True,
        skip_existing: bool = False,
        source_path: str | Path | None = None,
    ) -> Module | None:
        """Register single module from importlib spec"""
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        previous_module = sys.modules.get(module_name)
        previous_instance = None
        if previous_module is not None:
            previous_instance = next(
                (
                    instance
                    for instance in self.modules
                    if getattr(instance, "__python_module__", None) is previous_module
                ),
                None,
            )
        if skip_existing and previous_module is not None and any(
            not getattr(instance, "_unloading", False)
            and (
                getattr(instance, "__python_module__", None) is previous_module
                or getattr(instance.__class__, "__module__", None) == module_name
            )
            for instance in self.modules
        ):
            logger.debug(
                "Skipping module %s: namespace already owned by active module",
                module_name,
            )
            return None

        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module

        def _restore_sys_module() -> None:
            if sys.modules.get(module_name) is module:
                if previous_module is None or (
                    previous_instance is not None
                    and previous_instance not in self.modules
                ):
                    sys.modules.pop(module_name, None)
                else:
                    sys.modules[module_name] = previous_module

        def _normalize_req_name(spec_str: str) -> str:
            base = re.split(r"[<>=!~;@\[\s]", spec_str.strip(), maxsplit=1)[0]
            return re.sub(r"[-_.]+", "-", base).lower()

        async def _exec_module():
            attempted_declared = False
            declared_names: set[str] = set()
            attempted_missing: set[str] = set()
            while True:
                try:
                    spec.loader.exec_module(module)
                    break
                except ImportError as e:
                    if not install_requires or not getattr(spec.loader, "data", None):
                        raise

                    exc_name = getattr(e, "name", None) or ""
                    top_pkg = exc_name.split(".", 1)[0]
                    if top_pkg.lower() in INTERNAL_IMPORT_PACKAGES:
                        raise

                    data = spec.loader.data
                    if isinstance(data, bytes):
                        data = data.decode("utf-8", errors="ignore")

                    declared_requirements = (
                        parse_pip_requirements(data) if not attempted_declared else []
                    )

                    if declared_requirements:
                        requirements = declared_requirements
                        attempted_declared = True
                        declared_names.update(
                            _normalize_req_name(req) for req in declared_requirements
                        )
                    else:
                        missing_req = resolve_missing_requirement(e)
                        if not missing_req:
                            raise
                        missing_norm = _normalize_req_name(missing_req)
                        covered_by_declared = (
                            missing_norm in declared_names
                            or any(
                                d.startswith(missing_norm + "-")
                                for d in declared_names
                            )
                        )
                        if (
                            covered_by_declared
                            or missing_norm in attempted_missing
                            or len(attempted_missing) >= 5
                        ):
                            raise
                        attempted_missing.add(missing_norm)
                        requirements = [missing_req]

                    loader_mod = (
                        self.lookup("LoaderMod") if hasattr(self, "lookup") else None
                    )
                    if not loader_mod:
                        raise
                    install_reqs = loader_mod.install_requirements
                    result = await (
                        install_reqs(requirements, force=True)
                        if _callable_accepts_kwarg(install_reqs, "force")
                        else install_reqs(requirements)
                    )

                    importlib.invalidate_caches()

                    if not result:
                        raise

        ret = None
        try:
            source_data = (
                spec.loader.data.decode()
                if getattr(spec.loader, "data", None)
                else None
            )
            await _exec_module()
            if (
                skip_existing
                and source_path is not None
                and not os.path.isfile(source_path)
            ):
                logger.debug(
                    "Skipping module %s: source file %s was removed during import",
                    module_name,
                    source_path,
                )
                _restore_sys_module()
                return None

            module_classes = [
                value
                for value in vars(module).values()
                if inspect.isclass(value)
                and value is not Module
                and issubclass(value, Module)
            ]
            module_class = next(
                (value for value in module_classes if value.__module__ == module_name),
                module_classes[0] if module_classes else None,
            )
            if module_class is not None:
                if skip_existing and any(
                    not getattr(existing, "_unloading", False)
                    and existing.__class__.__name__.lower()
                    == module_class.__name__.lower()
                    for existing in self.modules
                ):
                    logger.debug(
                        "Skipping module %s: %s is already active",
                        module_name,
                        module_class.__name__,
                    )
                    _restore_sys_module()
                    return None
                ret = module_class()
            else:
                ret = module.register(module_name)
                if not isinstance(ret, Module):
                    raise TypeError(f"Instance is not a Module, it is {type(ret)}")

            if skip_existing and any(
                not getattr(existing, "_unloading", False)
                and existing.__class__.__name__.lower()
                == ret.__class__.__name__.lower()
                for existing in self.modules
            ):
                logger.debug(
                    "Skipping module %s: %s is already active",
                    module_name,
                    ret.__class__.__name__,
                )
                _restore_sys_module()
                return None

            ret.__python_module__ = module
            if hasattr(module, "__version__"):
                ret.__version__ = module.__version__
            ret.__origin__ = origin
            ret.__source__ = source_data or inspect.getsource(ret.__class__)
            if not hasattr(ret, "name"):
                ret.name = ret.strings["name"]

            if skip_existing:
                registered = await self.complete_registration(ret, skip_existing=True)
                if registered is False:
                    _restore_sys_module()
                    return None
            else:
                await self.complete_registration(ret)
            if save_fs:
                self.save_module_fs(ret)
        except BaseException:
            _restore_sys_module()
            if ret in self.modules:
                self.modules.remove(ret)
                await self._shutdown_module(ret, "failed registration")
            raise

        return ret

    def save_module_fs(self, instance: Module) -> Path | None:
        origin = getattr(instance, "__origin__", "") or ""
        if origin.lower().startswith(("<core", "<file")):
            return None

        source = getattr(instance, "__source__", None)
        if not source:
            return None

        Path(LOADED_MODULES_DIR).mkdir(parents=True, exist_ok=True)
        path = Path(LOADED_MODULES_DIR) / (
            f"{instance.__class__.__name__}_{self.client.tg_id}.py"
        )
        main._atomic_write_text(path, source)
        logger.debug("Saved class %s to path %s", instance.__class__.__name__, path)
        return path

    @staticmethod
    def _forget_module_namespace(
        instance: Module,
        loaded_modules: typing.Iterable[Module] | None = None,
    ):
        """Only remove the Python namespace owned by this exact instance."""
        module = getattr(instance, "__python_module__", None)
        if module is not None:
            mod_name = getattr(module, "__name__", None)
            if mod_name and sys.modules.get(mod_name) is module:
                if loaded_modules is None:
                    loaded_modules = (
                        getattr(getattr(instance, "allmodules", None), "modules", ())
                        or ()
                    )
                still_used = any(
                    other is not instance
                    and (
                        getattr(other, "__python_module__", None) is module
                        or getattr(other.__class__, "__module__", None) == mod_name
                    )
                    for other in loaded_modules
                )
                if not still_used:
                    sys.modules.pop(mod_name, None)
            del instance.__python_module__

    def add_aliases(self, aliases: dict):
        """Saves aliases and applies them to <core>/<file> modules"""
        if not isinstance(aliases, dict):
            return
        for alias, cmd in aliases.items():
            if not isinstance(alias, str) or not isinstance(cmd, str):
                continue
            normalized_alias = alias.lower().strip()
            parts = cmd.split(maxsplit=1)
            if not normalized_alias or not parts:
                continue
            normalized_cmd = parts[0].lower()
            rest = parts[1] if len(parts) > 1 else None
            self.aliases[normalized_alias] = (
                f"{normalized_cmd} {rest}" if rest else normalized_cmd
            )

    def _is_module_disabled(self, instance: Module) -> bool:
        """Check whether the module instance should not be registered"""
        return getattr(instance, "_unloading", False)

    def register_raw_handlers(self, instance: Module):
        """Register event handlers for a module"""
        if self._is_module_disabled(instance):
            return
        for name, handler in utils.iter_module_attrs(instance):
            if getattr(handler, "is_raw_handler", False):
                self.client.dispatcher.raw_handlers.append(handler)
                logger.debug(
                    "Registered raw handler %s for %s. ID: %s",
                    name,
                    instance.__class__.__name__,
                    handler.id,
                )

    def register_bot_update_handlers(self, instance: Module):
        """Register bot update handlers for a module"""
        if self._is_module_disabled(instance):
            return
        for name, handler in utils.iter_module_attrs(instance):
            if not getattr(handler, "is_bot_update_handler", False):
                continue

            for update_type in getattr(handler, "bot_update_types", []):
                self.inline.register_bot_update_handler(
                    f"{handler.id}_{update_type}",
                    update_type,
                    handler,
                )
                logger.debug(
                    "Registered bot update handler %s (%s) for module %s, update type %s",
                    name,
                    handler.id,
                    instance.__class__.__name__,
                    update_type,
                )

    def unregister_bot_update_handlers(self, instance: Module, purpose: str):
        """Unregister bot update handlers for a module"""
        registered_map = getattr(self.inline, "_bot_update_handlers", None)
        for name, handler in utils.iter_module_attrs(instance):
            if not getattr(handler, "is_bot_update_handler", False):
                continue

            for update_type in getattr(handler, "bot_update_types", []):
                key = f"{handler.id}_{update_type}"
                if isinstance(registered_map, dict) and key in registered_map:
                    reg_handler = registered_map[key][1]
                    while isinstance(reg_handler, partial):
                        reg_handler = reg_handler.func
                    reg_owner = getattr(reg_handler, "__self__", None)
                    if reg_owner is not None and reg_owner is not instance:
                        continue
                self.inline.unregister_bot_update_handler(key)
                logger.debug(
                    "Unregistered bot update handler %s of module %s for %s",
                    name,
                    instance.__class__.__name__,
                    purpose,
                )

    @property
    def _remove_core_protection(self) -> bool:
        from . import main

        return self._db.get(main.__name__, "remove_core_protection", False)

    def register_commands(self, instance: Module):
        """Register commands from instance"""
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        if instance.__origin__.startswith("<core"):
            self._core_commands += list(
                map(lambda x: x.lower(), list(instance.heroku_commands))
            )

        if self._is_module_disabled(instance):
            return

        registered_commands = set()
        for _command, cmd in instance.heroku_commands.items():
            # Restrict overwriting core modules' commands
            if (
                not self._remove_core_protection
                and _command.lower() in self._core_commands
                and not instance.__origin__.startswith("<core")
            ):
                with contextlib.suppress(Exception):
                    self.modules.remove(instance)

                raise CoreOverwriteError(command=_command)

            name = _command.lower()
            handlers = self._command_handlers.setdefault(name, [])
            if cmd not in handlers:
                handlers.append(cmd)
            self.commands[name] = cmd
            registered_commands.add(name)

        self._rebuild_alias_index()
        self._tables_dirty = True

        for alias, cmd in self.aliases.copy().items():
            if not isinstance(cmd, str):
                continue
            _cmd = cmd.split(maxsplit=1)
            if _cmd and _cmd[0].lower() in registered_commands:
                self.add_alias(alias, *_cmd)

        self.register_inline_stuff(instance)

    def register_inline_stuff(self, instance: Module):
        if self._is_module_disabled(instance):
            return
        self._tables_dirty = True
        self.inline._reset_reverse_lookup_cache()
        inline_owners = self.__dict__.setdefault("_inline_handler_owners", {})
        callback_owners = self.__dict__.setdefault("_callback_handler_owners", {})

        def _owner_of(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None)

        for name, func in instance.heroku_inline_handlers.copy().items():
            key = name.lower()
            if key in self.inline_handlers:
                existing = self.inline_handlers[key]
                existing_owner = inline_owners.get(key) or _owner_of(existing)
                if existing_owner is not None and existing_owner is not instance:
                    logger.debug(
                        "Duplicate inline_handler %s of %s",
                        name,
                        instance.__class__.__name__,
                    )

                logger.debug(
                    "Replacing inline_handler %s for %s",
                    existing,
                    instance.__class__.__name__,
                )

            self.inline_handlers[key] = func
            inline_owners[key] = instance

        for name, func in instance.heroku_callback_handlers.copy().items():
            key = name.lower()
            if key in self.callback_handlers:
                existing = self.callback_handlers[key]
                existing_owner = callback_owners.get(key) or _owner_of(existing)
                if existing_owner is not None and existing_owner is not instance:
                    logger.debug(
                        "Duplicate callback_handler %s of %s",
                        name,
                        instance.__class__.__name__,
                    )

            self.callback_handlers[key] = func
            callback_owners[key] = instance

    def unregister_inline_stuff(self, instance: Module, purpose: str):
        self._tables_dirty = True
        self.inline._reset_reverse_lookup_cache()

        def owned(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None) is instance

        inline_owners = self.__dict__.setdefault("_inline_handler_owners", {})
        callback_owners = self.__dict__.setdefault("_callback_handler_owners", {})

        inst_inline = {
            name.lower(): func
            for name, func in instance.heroku_inline_handlers.copy().items()
        }
        for key, existing in list(self.inline_handlers.items()):
            lowered = key.lower()
            recorded_owner = inline_owners.get(key)
            if recorded_owner is None:
                recorded_owner = inline_owners.get(lowered)
            if recorded_owner is not None:
                should_remove = recorded_owner is instance
            else:
                should_remove = owned(existing) or (
                    lowered in inst_inline and inst_inline[lowered] is existing
                )
            if should_remove:
                del self.inline_handlers[key]
                inline_owners.pop(key, None)
                inline_owners.pop(lowered, None)
                logger.debug(
                    "Unregistered inline_handler %s of %s for %s",
                    key,
                    instance.__class__.__name__,
                    purpose,
                )

        inst_callback = {
            name.lower(): func
            for name, func in instance.heroku_callback_handlers.copy().items()
        }
        for key, existing in list(self.callback_handlers.items()):
            lowered = key.lower()
            recorded_owner = callback_owners.get(key)
            if recorded_owner is None:
                recorded_owner = callback_owners.get(lowered)
            if recorded_owner is not None:
                should_remove = recorded_owner is instance
            else:
                should_remove = owned(existing) or (
                    lowered in inst_callback and inst_callback[lowered] is existing
                )
            if should_remove:
                del self.callback_handlers[key]
                callback_owners.pop(key, None)
                callback_owners.pop(lowered, None)
                logger.debug(
                    "Unregistered callback_handler %s of %s for %s",
                    key,
                    instance.__class__.__name__,
                    purpose,
                )

        custom_map = getattr(self.inline, "_custom_map", {})
        units = getattr(self.inline, "_units", {})
        removed_unit_ids = set()
        removed_callback_ids = set()

        def _strip_buttons(rows):
            cleaned = []
            for row in rows:
                if not isinstance(row, (list, tuple)):
                    continue
                kept_row = []
                for button in row:
                    if not isinstance(button, dict):
                        kept_row.append(button)
                        continue
                    if owned(button.get("callback")) or owned(button.get("handler")):
                        if cb_id := button.get("_callback_data"):
                            removed_callback_ids.add(cb_id)
                        continue
                    kept_row.append(button)
                if kept_row:
                    cleaned.append(kept_row)
            return cleaned

        for unit_id, unit in list(units.items()):
            if not isinstance(unit, dict):
                continue

            next_owned = owned(unit.get("next_handler"))
            caption = unit.get("caption")
            caption_owned = callable(caption) and owned(caption)

            if next_owned or caption_owned:
                unit["_unloading"] = True
                unit.pop("slideshow", None)
                slideshow_task = unit.pop("_slideshow_task", None)
                if slideshow_task is not None and not slideshow_task.done():
                    slideshow_task.cancel()
                if unit.get("future") is not None:
                    with contextlib.suppress(Exception):
                        unit["future"].set()
                for field in ("buttons", "custom_buttons"):
                    for row in unit.get(field, []) or ():
                        if not isinstance(row, (list, tuple)):
                            continue
                        for button in row:
                            if isinstance(button, dict) and (
                                cb_id := button.get("_callback_data")
                            ):
                                removed_callback_ids.add(cb_id)
                units.pop(unit_id, None)
                removed_unit_ids.add(unit_id)
                continue

            if "buttons" in unit:
                unit["buttons"] = _strip_buttons(unit.get("buttons") or ())

            if "custom_buttons" in unit:
                cleaned_custom = _strip_buttons(unit.get("custom_buttons") or ())
                if cleaned_custom:
                    unit["custom_buttons"] = cleaned_custom
                else:
                    unit.pop("custom_buttons", None)

            if owned(unit.get("on_unload")):
                unit.pop("on_unload", None)

        for key, entry in list(custom_map.items()):
            if (
                key in removed_callback_ids
                or (
                    isinstance(entry, dict)
                    and entry.get("unit_id") in removed_unit_ids
                )
                or (isinstance(entry, dict) and owned(entry.get("handler")))
            ):
                custom_map.pop(key, None)

        if invalidate := getattr(
            self.inline, "_invalidate_button_index", None
        ):
            invalidate()
        elif hasattr(self.inline, "_callback_index"):
            self.inline._callback_index = None

    def register_watchers(self, instance: Module):
        """Register watcher from instance"""
        if self._is_module_disabled(instance):
            return
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        self._tables_dirty = True

        for _watcher in list(self.watchers):
            owner = getattr(_watcher, "__self__", None)
            if owner is instance or (
                owner is not None
                and owner.__class__.__name__ == instance.__class__.__name__
            ):
                logger.debug("Removing watcher %s for update", _watcher)
                self.watchers.remove(_watcher)

        for _watcher in instance.heroku_watchers.values():
            self.watchers += [_watcher]

    def _build_lookup_index(self):
        libs = self.libraries
        mods = self.modules
        lib_ids = list(map(id, libs))
        mod_ids = list(map(id, mods))
        mod_types = list(map(type, mods))
        lib_names = [getattr(lib, "name", "") for lib in libs]
        mod_names = [getattr(mod, "name", "") for mod in mods]
        all_have_name = all(hasattr(lib, "name") for lib in libs) and all(
            hasattr(mod, "name") for mod in mods
        )
        index: dict[str, Module | Library] = {}
        # Libraries take precedence over modules (matching original lookup order)
        for lib, lib_name in zip(libs, lib_names):
            if isinstance(lib_name, str) and lib_name:
                index.setdefault(lib_name.lower(), lib)
        for mod, mod_cls, mod_name in zip(mods, mod_types, mod_names):
            index.setdefault(mod_cls.__name__.lower(), mod)
            if isinstance(mod_name, str) and mod_name:
                index.setdefault(mod_name.lower(), mod)
        cache = (
            lib_ids,
            lib_names,
            mod_ids,
            mod_types,
            mod_names,
            all_have_name,
            index,
        )
        self._lookup_cache = cache
        return cache

    def lookup(
        self,
        modname: str,
    ) -> bool | Module | Library:
        libs = self.libraries
        mods = self.modules
        try:
            (
                c_lib_ids,
                c_lib_names,
                c_mod_ids,
                c_mod_types,
                c_mod_names,
                all_have_name,
                index,
            ) = self._lookup_cache
            if (
                list(map(id, libs)) != c_lib_ids
                or list(map(id, mods)) != c_mod_ids
                or list(map(type, mods)) != c_mod_types
                or (
                    (
                        list(map(_GET_NAME, libs)) != c_lib_names
                        or list(map(_GET_NAME, mods)) != c_mod_names
                    )
                    if all_have_name
                    else (
                        [getattr(lib, "name", "") for lib in libs] != c_lib_names
                        or [getattr(mod, "name", "") for mod in mods] != c_mod_names
                    )
                )
            ):
                index = self._build_lookup_index()[6]
        except AttributeError:
            index = self._build_lookup_index()[6]

        return index.get(modname.lower(), False)

    @property
    def get_approved_channel(self):
        return self.__approve.pop(0) if self.__approve else None

    def get_prefix(self, ent_id: int = None) -> str:
        """Get command prefix"""
        from . import main

        return utils.user_prefixes(
            self._db, main.__name__, ent_id, self.client.tg_id
        )[0]

    def get_prefixes(self) -> set[str]:
        """Get all command prefixes"""
        from . import main

        prefixes = utils.user_prefixes(self._db, main.__name__)
        for value in self._db.get(main.__name__, "command_prefixes", {}).values():
            prefixes.extend(utils.normalize_prefixes(value))
        return set(prefixes)

    async def complete_registration(
        self,
        instance: Module,
        skip_existing: bool = False,
    ) -> bool:
        """Complete registration of instance"""
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        def _public_name(mod: Module) -> str:
            mod_name = getattr(mod, "name", None)
            if isinstance(mod_name, str) and mod_name:
                return mod_name
            strings = getattr(mod, "strings", None)
            if isinstance(strings, dict):
                val = strings.get("name")
                if isinstance(val, str) and val:
                    return val
            return ""

        locks = self.__dict__.setdefault("_registration_locks", {})
        inst_cls_lower = instance.__class__.__name__.lower()
        lock = locks.get(inst_cls_lower)
        if lock is None:
            lock = asyncio.Lock()
            locks[inst_cls_lower] = lock

        async with lock:
            if skip_existing and any(
                not getattr(module, "_unloading", False)
                and module.__class__.__name__.lower() == inst_cls_lower
                for module in self.modules
            ):
                return False

            inst_origin = str(getattr(instance, "__origin__", "") or "")
            is_core_instance = inst_origin.startswith("<core")

            if not self._remove_core_protection:
                inst_name_lower = _public_name(instance).lower()
                inst_identifiers = {
                    ident
                    for ident in (inst_cls_lower, inst_name_lower)
                    if ident
                }

                for module in self.modules:
                    mod_origin = str(getattr(module, "__origin__", "") or "")
                    if not mod_origin.startswith("<core"):
                        continue
                    mod_cls_name = module.__class__.__name__
                    mod_identifiers = {
                        ident
                        for ident in (
                            mod_cls_name.lower(),
                            _public_name(module).lower(),
                        )
                        if ident
                    }
                    if inst_identifiers & mod_identifiers:
                        raise CoreOverwriteError(
                            module=(
                                mod_cls_name[:-3]
                                if mod_cls_name.endswith("Mod")
                                else mod_cls_name
                            )
                        )

                if not is_core_instance:
                    core_commands = {
                        cmd.lower()
                        for cmd in (getattr(self, "_core_commands", ()) or ())
                        if isinstance(cmd, str)
                    }
                    for module in self.modules:
                        if str(getattr(module, "__origin__", "") or "").startswith(
                            "<core"
                        ):
                            mod_cmds = getattr(module, "heroku_commands", None)
                            if not isinstance(mod_cmds, dict):
                                mod_cmds = getattr(module, "commands", None)
                            if isinstance(mod_cmds, dict):
                                core_commands.update(
                                    cmd.lower()
                                    for cmd in mod_cmds
                                    if isinstance(cmd, str)
                                )

                    inst_cmds = getattr(instance, "heroku_commands", None)
                    if not isinstance(inst_cmds, dict):
                        inst_cmds = getattr(instance, "commands", None)
                    if isinstance(inst_cmds, dict):
                        for _command in inst_cmds:
                            if (
                                isinstance(_command, str)
                                and _command.lower() in core_commands
                            ):
                                raise CoreOverwriteError(command=_command)

            instance.allmodules = self
            instance.internal_init()

            for module in list(self.modules):
                if module.__class__.__name__.lower() == inst_cls_lower:
                    logger.debug("Removing module %s for update", module)
                    if getattr(module, "_ratko_ready", False):
                        save_module_config(module)
                    await self._shutdown_module(module, "update")
                    if module in self.modules:
                        self.modules.remove(module)

            if skip_existing and any(
                not getattr(module, "_unloading", False)
                and module.__class__.__name__.lower() == inst_cls_lower
                for module in self.modules
            ):
                return False

            instance._ratko_ready = False
            self.modules += [instance]
            if hasattr(self, "_lookup_cache"):
                del self._lookup_cache
            return True

    def _rebuild_alias_index(self) -> None:
        """Rebuild the alias lookup index from all registered command handlers.

        Scans all handlers in self._command_handlers (falling back to
        self.commands) so decorator aliases on shadowed commands are
        preserved, while keeping first-registered command precedence and
        tracking the exact handler(s) that declared each decorator alias.
        """
        from types import MethodType

        alias_index = {}
        alias_handlers = {}
        command_handlers = getattr(self, "_command_handlers", None) or {}
        seen_commands = set()

        def _index_handler(command_name: str, handler) -> None:
            _command = handler.__func__ if type(handler) is MethodType else handler
            aliases = getattr(_command, "aliases", None) or []
            if not aliases and getattr(_command, "alias", None):
                aliases = [_command.alias]

            for _alias in aliases:
                alias_lower = _alias.lower()
                owner_cmd = alias_index.setdefault(alias_lower, command_name)
                if owner_cmd == command_name:
                    bucket = alias_handlers.setdefault(alias_lower, [])
                    if handler not in bucket:
                        bucket.append(handler)

        for command_name, default_cmd in self.commands.items():
            seen_commands.add(command_name)
            handlers = command_handlers.get(command_name)
            if not handlers:
                handlers = (default_cmd,)
            elif default_cmd not in handlers:
                handlers = (*handlers, default_cmd)

            for handler in handlers:
                _index_handler(command_name, handler)

        for command_name, handlers in command_handlers.items():
            if command_name in seen_commands or not handlers:
                continue
            for handler in handlers:
                _index_handler(command_name, handler)

        self._alias_index = alias_index
        self._alias_handlers = alias_handlers

    def find_alias(
        self,
        alias: str,
        include_legacy: bool = False,
    ) -> str | None:
        if not alias:
            return None

        # Core command names never resolve through aliases (checked at
        # query time, matching the former per-candidate condition)
        lowered = alias.lower()
        if lowered not in self._core_commands and lowered in self._alias_index:
            return self._alias_index[lowered]

        if include_legacy and lowered in self.aliases:
            return self.aliases[lowered]

        return None

    def dispatch(self, _command: str):
        """Dispatch command to appropriate module"""
        text, handlers = self.dispatch_candidates(_command)
        return text, handlers[-1] if handlers else None

    def dispatch_candidates(self, _command: str):
        """Dispatch command to all modules, which provide it"""
        lowered = _command.lower()
        for source, text in (
            ("direct", _command),
            ("user_alias", self.aliases.get(lowered)),
            ("decorator_alias", self.find_alias(_command)),
        ):
            if not isinstance(text, str) or not text:
                continue
            parts = text.split()
            if not parts:
                continue
            name = parts[0].lower()
            if name not in self.commands:
                continue
            if source == "decorator_alias":
                alias_handlers_map = getattr(self, "_alias_handlers", None)
                if isinstance(alias_handlers_map, dict):
                    specific = alias_handlers_map.get(lowered)
                    if specific:
                        return text, list(specific)
            handlers = self._command_handlers.get(name, [self.commands[name]])
            return text, handlers
        return _command, []

    def send_config(self, skip_hook: bool = False):
        """Configure modules"""
        for mod in self.modules:
            self.send_config_one(mod, skip_hook)

    def send_config_one(self, mod: Module, skip_hook: bool = False):
        """Send config to single instance"""
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        if hasattr(mod, "config"):
            getter = getattr(self._db, "get_nocopy", None) or self._db.get
            modcfg = getter(
                mod.__class__.__name__,
                "__config__",
                {},
            )
            try:
                for conf in mod.config:
                    with contextlib.suppress(validators.ValidationError):
                        mod.config.set_no_raise(
                            conf,
                            (
                                modcfg[conf]
                                if conf in modcfg
                                else os.environ.get(f"{mod.__class__.__name__}.{conf}")
                                or mod.config.getdef(conf)
                            ),
                        )
            except AttributeError:
                logger.warning(
                    "Got invalid config instance. Expected `ModuleConfig`, got %s, %s",
                    type(mod.config),
                    mod.config,
                )

        if not hasattr(mod, "name"):
            mod.name = mod.strings["name"]
            if hasattr(self, "_lookup_cache"):
                del self._lookup_cache

        if skip_hook:
            return

        if not hasattr(mod, "strings"):
            mod.strings = {}

        mod.strings = Strings(mod, self.translator)
        mod.translator = self.translator

        try:
            mod.config_complete()
        except Exception as e:
            logger.exception("Failed to send mod config complete signal due to %s", e)
            raise

    async def send_ready_one_wrapper(self, *args, **kwargs):
        """Wrapper for send_ready_one"""
        try:
            await self.send_ready_one(*args, **kwargs)
        except Exception as e:
            logger.exception("Failed to send mod init complete signal due to %s", e)

    async def send_ready(self):
        """Send all data to all modules"""
        ready_event = asyncio.Event()
        self._ready_event = ready_event
        try:
            await asyncio.gather(
                *[self.send_ready_one_wrapper(mod) for mod in self.modules]
            )
        finally:
            ready_event.set()

    async def send_ready_one(
        self,
        mod: Module,
        no_self_unload: bool = False,
        from_dlmod: bool = False,
    ):
        try:
            return await self._send_ready_one(mod, no_self_unload, from_dlmod)
        except (SelfUnload, SelfSuspend):
            raise
        except (Exception, asyncio.CancelledError):
            try:
                await self._shutdown_module(mod, "failed initialization")
            finally:
                if mod in self.modules:
                    self.modules.remove(mod)
            raise

    async def _send_ready_one(
        self,
        mod: Module,
        no_self_unload: bool = False,
        from_dlmod: bool = False,
    ):
        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        if getattr(mod, "_unloading", False) or mod not in self.modules:
            return

        # Bind InfiniteLoop attributes before on_dlmod() / client_ready() so loops
        # started during initialization already know their module_instance, respect
        # _unloading, and never spin waiting for module_instance to be assigned.
        for _, method in utils.iter_module_attrs(mod):
            if isinstance(method, InfiniteLoop):
                setattr(method, "module_instance", mod)

        async def _run_managed(coro):
            if getattr(mod, "_unloading", False) is True:
                if inspect.iscoroutine(coro):
                    coro.close()
                return None

            if not inspect.iscoroutine(coro):

                async def _await_wrapper(awaitable):
                    return await awaitable

                coro = _await_wrapper(coro)

            task = asyncio.create_task(coro)
            managed = mod.__dict__.get("_managed_tasks")
            if not isinstance(managed, set):
                managed = set()
                mod._managed_tasks = managed
            managed.add(task)
            task.add_done_callback(managed.discard)

            waiter = asyncio.get_running_loop().create_future()

            def _on_done(_task):
                if not waiter.done():
                    waiter.set_result(None)

            task.add_done_callback(_on_done)
            try:
                await waiter
            except asyncio.CancelledError:
                if not task.done():
                    task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                except Exception:
                    logger.exception(
                        "Managed ready task %s raised during outer cancellation cleanup",
                        task,
                    )
                raise

            if task.cancelled():
                if (
                    getattr(mod, "_unloading", False) is True
                    or mod not in self.modules
                ):
                    return None
                raise asyncio.CancelledError()
            return task.result()

        if from_dlmod:
            try:
                if len(inspect.signature(mod.on_dlmod).parameters) == 2:
                    await _run_managed(mod.on_dlmod(self.client, self._db))
                else:
                    await _run_managed(mod.on_dlmod())
            except Exception:
                logger.info("Can't process `on_dlmod` hook", exc_info=True)

            if getattr(mod, "_unloading", False) or mod not in self.modules:
                return

        try:
            if len(inspect.signature(mod.client_ready).parameters) == 2:
                await _run_managed(mod.client_ready(self.client, self._db))
            else:
                await _run_managed(mod.client_ready())
        except SelfUnload as e:
            if no_self_unload:
                raise e

            logger.debug("Unloading %s, because it raised SelfUnload", mod)
            await self._shutdown_module(mod, "failed initialization")
            if mod in self.modules:
                self.modules.remove(mod)
            return
        except SelfSuspend as e:
            mod._ratko_ready = False
            mod._ratko_suspended = True
            if unreg_ph := getattr(utils, "unregister_placeholders", None):
                try:
                    unreg_ph(mod)
                except Exception:
                    logger.exception(
                        "Unable to unregister placeholders for suspended %s",
                        mod,
                    )
            for unregister in (
                self.unregister_raw_handlers,
                self.unregister_bot_update_handlers,
                self.unregister_commands,
                self.unregister_watchers,
                self.unregister_inline_stuff,
                self.unregister_event_handlers,
            ):
                try:
                    unregister(mod, "suspend")
                except Exception:
                    logger.exception(
                        "Unable to unregister %s for suspended %s",
                        unregister.__name__,
                        mod,
                    )
            tasks = set(getattr(mod, "_managed_tasks", ()))
            for _, method in utils.iter_module_attrs(mod):
                if isinstance(method, InfiniteLoop):
                    method.status = False
                    if method._task is not None:
                        tasks.add(method._task)
                    tasks.update(getattr(method, "_stopping_tasks", ()))
            tasks.discard(asyncio.current_task())
            for task in tasks:
                if not task.done():
                    task.cancel()
            if tasks:
                await self._wait_module_tasks(
                    tasks, mod, "suspend task cancellation"
                )
            if no_self_unload:
                raise e

            logger.debug("Suspending %s, because it raised SelfSuspend", mod)
            return
        except Exception as e:
            logger.exception(
                (
                    "Failed to send mod init complete signal for %s due to %s,"
                    " attempting unload"
                ),
                mod,
                e,
            )
            await self._shutdown_module(mod, "failed initialization")
            if mod in self.modules:
                self.modules.remove(mod)
            raise

        if getattr(mod, "_unloading", False) or mod not in self.modules:
            return

        # Check for pack_url and load translations
        pack_url = None
        # Avoid splitting large sources without a marker. Preserve the legacy
        # parser's support for spaces anywhere in the directive.
        if hasattr(mod, "__source__") and re.search(
            r"# *p *a *c *k *u *r *l *:", mod.__source__
        ):
            pack_url = next(
                (
                    line.replace(" ", "").split("#packurl:", maxsplit=1)[1]
                    for line in mod.__source__.splitlines()
                    if line.replace(" ", "").startswith("#packurl:")
                ),
                None,
            )

            if pack_url and (
                translations := await self.translator.load_module_translations(
                    pack_url,
                    MODULES_LANGPACKS_PATH
                    / f"{self.client.tg_id}_{mod.__class__.__name__}.yml",
                    cache_only=not from_dlmod,
                )
            ):
                mod.strings.external_strings = translations

        if getattr(mod, "_unloading", False) or mod not in self.modules:
            return

        for _, method in utils.iter_module_attrs(mod):
            if isinstance(method, InfiniteLoop):
                setattr(method, "module_instance", mod)

                if method.autostart:
                    method.start()

                logger.debug("Added module %s to method %s", mod, method)

        self.unregister_commands(mod, "update")
        self.unregister_raw_handlers(mod, "update")
        self.unregister_bot_update_handlers(mod, "update")

        self.register_commands(mod)
        self.register_watchers(mod)
        self.register_raw_handlers(mod)
        self.register_bot_update_handlers(mod)
        mod._ratko_suspended = False
        mod._ratko_ready = True

        if pack_url and not from_dlmod:

            async def refresh_translations():
                translations = await self.translator.load_module_translations(
                    pack_url,
                    MODULES_LANGPACKS_PATH
                    / f"{self.client.tg_id}_{mod.__class__.__name__}.yml",
                )
                if translations:
                    mod.strings.external_strings = translations

            mod.create_task(refresh_translations())

    def get_classname(self, name: str) -> str:
        return next(
            (
                module.__class__.__module__
                for module in reversed(self.modules)
                if name in (module.name, module.__class__.__module__)
            ),
            name,
        )

    async def unload_module(
        self,
        classname: str,
        *,
        timed_out: list[str] | None = None,
        save_config: bool = True,
    ) -> list[str]:
        """Remove module and all stuff from it"""
        worked = []
        timed_out_mods: list[str] = []
        self._last_unload_timed_out = timed_out_mods

        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        target_lower = classname.lower()
        matches = [
            module
            for module in self.modules.copy()
            if target_lower
            in (
                str(getattr(module, "name", "") or "").lower(),
                module.__class__.__name__.lower(),
            )
        ]
        non_core_matches = [
            module
            for module in matches
            if not str(getattr(module, "__origin__", "") or "").startswith("<core")
        ]
        candidates = non_core_matches if non_core_matches else matches

        for module in candidates:
            if not self._remove_core_protection and str(
                getattr(module, "__origin__", "") or ""
            ).startswith("<core"):
                raise CoreUnloadError(module.__class__.__name__)

            name = module.__class__.__name__
            if module not in self.modules:
                continue

            if save_config:
                try:
                    save_module_config(module)
                except Exception:
                    logger.exception(
                        "Failed to save settings for %s during unload",
                        name,
                    )

            worked += [name]

            path = os.path.join(
                LOADED_MODULES_DIR,
                f"{name}_{self.client.tg_id}.py",
            )

            if os.path.isfile(path):
                try:
                    os.remove(path)
                    logger.debug("Removed %s file at path %s", name, path)
                except FileNotFoundError:
                    pass

            logger.debug("Removing module %s for unload", module)
            if module in self.modules:
                self.modules.remove(module)
            if hasattr(self, "_lookup_cache"):
                del self._lookup_cache

            if await self._shutdown_module(module, "unload"):
                timed_out_mods.append(name)
                if timed_out is not None:
                    timed_out.append(name)

        logger.debug("Worked: %s", worked)
        return worked

    async def _shutdown_module(self, module: Module, purpose: str) -> bool:
        existing = getattr(module, "_shutdown_task", None)
        if existing is None:
            module._unloading = True
            if unreg_ph := getattr(utils, "unregister_placeholders", None):
                try:
                    unreg_ph(module)
                except Exception:
                    logger.exception(
                        "Unable to unregister placeholders for %s",
                        module,
                    )
            caller = asyncio.current_task()
            existing = asyncio.create_task(
                self._finish_shutdown(module, purpose, caller)
            )
            module._shutdown_task = existing
        return bool(await asyncio.shield(existing))

    async def _wait_module_tasks(self, tasks, module, phase) -> bool:
        if not tasks:
            return False
        done, pending = await asyncio.wait(tasks, timeout=5)
        for task in done:
            if not task.cancelled():
                error = task.exception()
                if error is not None:
                    logger.error(
                        "Module %s failed during %s",
                        module,
                        phase,
                        exc_info=(type(error), error, error.__traceback__),
                    )
        for task in pending:
            task.cancel()
            task.add_done_callback(self._consume_shutdown_result)
        if pending:
            logger.warning(
                "Module %s: %s timed out (%s tasks)",
                module,
                phase,
                len(pending),
            )
            return True
        return False

    @staticmethod
    def _consume_shutdown_result(task):
        if task.cancelled():
            return
        error = task.exception()
        if error is not None:
            logger.error(
                "Delayed shutdown task %s failed after timeout",
                task,
                exc_info=(type(error), error, error.__traceback__),
            )

    async def _finish_shutdown(self, module: Module, purpose: str, caller) -> bool:
        try:
            return bool(
                await self._finish_shutdown_handlers(module, purpose, caller)
            )
        finally:
            self._forget_module_namespace(module, self.modules)

    async def _finish_shutdown_handlers(
        self, module: Module, purpose: str, caller
    ) -> bool:
        if unreg_ph := getattr(utils, "unregister_placeholders", None):
            try:
                unreg_ph(module)
            except Exception:
                logger.exception(
                    "Unable to unregister placeholders for %s",
                    module,
                )

        for unregister in (
            self.unregister_raw_handlers,
            self.unregister_bot_update_handlers,
            self.unregister_commands,
            self.unregister_watchers,
            self.unregister_inline_stuff,
            self.unregister_event_handlers,
        ):
            try:
                unregister(module, purpose)
            except Exception:
                logger.exception(
                    "Unable to unregister %s for %s",
                    unregister.__name__,
                    module,
                )

        tasks = set(getattr(module, "_managed_tasks", ()))
        for _, method in utils.iter_module_attrs(module):
            if isinstance(method, InfiniteLoop):
                method.status = False
                if method._task is not None:
                    tasks.add(method._task)
                tasks.update(getattr(method, "_stopping_tasks", ()))
        tasks.discard(caller)
        tasks.discard(asyncio.current_task())
        for task in tasks:
            if not task.done():
                task.cancel()
        tasks_timed_out = await self._wait_module_tasks(
            tasks, module, "task cancellation"
        )

        async def unload():
            result = module.on_unload()
            if inspect.isawaitable(result):
                await result

        unload_timed_out = await self._wait_module_tasks(
            {asyncio.create_task(unload())}, module, "on_unload"
        )
        return bool(tasks_timed_out or unload_timed_out)

    def unregister_loops(self, instance: Module, purpose: str):
        for name, method in utils.iter_module_attrs(instance):
            if isinstance(method, InfiniteLoop):
                logger.debug(
                    "Stopping loop for %s in module %s, method %s",
                    purpose,
                    instance.__class__.__name__,
                    name,
                )
                method.stop()

    def unregister_event_handlers(self, instance: Module, purpose: str):
        """Remove raw telethon-level event handlers added by the module.

        Modules may register handlers directly via
        ``client.add_event_handler()`` (typically from ``client_ready``).
        Those registrations are not tracked by any loader table, so
        without this cleanup an unloaded module keeps receiving events
        and acting on its load-time config until the process restarts
        (a "zombie module").
        """

        def owned(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None) is instance

        removed = 0
        clients = [self.client, *self.allclients]
        bot_client = getattr(getattr(self, "inline", None), "_bot_client", None)
        if bot_client is not None:
            clients.append(bot_client)
        # The loader's own client is normally part of allclients already;
        # deduplicate by object identity so unhashable test stubs also work
        seen_clients = set()
        for client in clients:
            if client is None or id(client) in seen_clients:
                continue
            seen_clients.add(id(client))
            list_handlers = getattr(client, "list_event_handlers", None)
            remove_handler = getattr(client, "remove_event_handler", None)
            if not callable(list_handlers) or not callable(remove_handler):
                continue
            for callback, event in list(list_handlers()):
                if owned(callback):
                    removed += remove_handler(callback, event)

        if removed:
            logger.debug(
                "Unregistered %s event handlers of %s for %s",
                removed,
                instance.__class__.__name__,
                purpose,
            )

    def unregister_commands(self, instance: Module, purpose: str):
        self._tables_dirty = True

        def owned(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None) is instance

        for name, handlers in list(self._command_handlers.items()):
            remaining = [handler for handler in handlers if not owned(handler)]
            if remaining:
                self._command_handlers[name] = remaining
                self.commands[name] = remaining[-1]
            else:
                del self._command_handlers[name]
                self.commands.pop(name, None)
                if purpose != "update":
                    for alias, command in list(self.aliases.items()):
                        if not isinstance(command, str):
                            continue
                        parts = command.split()
                        if parts and parts[0].lower() == name:
                            del self.aliases[alias]

        self._rebuild_alias_index()

    def unregister_watchers(self, instance: Module, purpose: str):
        self._tables_dirty = True

        def owned(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None) is instance

        for _watcher in self.watchers.copy():
            if owned(_watcher):
                logger.debug(
                    "Removing watcher %s of module %s for %s",
                    _watcher,
                    instance.__class__.__name__,
                    purpose,
                )
                self.watchers.remove(_watcher)

    def unregister_raw_handlers(self, instance: Module, purpose: str):
        """Unregister event handlers for a module"""

        def owned(handler):
            while isinstance(handler, partial):
                handler = handler.func
            return getattr(handler, "__self__", None) is instance

        for handler in self.client.dispatcher.raw_handlers.copy():
            if owned(handler):
                self.client.dispatcher.raw_handlers.remove(handler)
                logger.debug(
                    "Unregistered raw handler of module %s for %s. ID: %s",
                    instance.__class__.__name__,
                    purpose,
                    handler.id,
                )

    def add_alias(self, alias: str, cmd: str, args: str = None) -> bool:
        """Make an alias"""
        if not isinstance(alias, str) or not isinstance(cmd, str):
            return False

        alias = alias.lower().strip()
        cmd = cmd.lower().strip()
        if not alias or not cmd or cmd not in self.commands:
            return False

        self.aliases[alias] = f"{cmd} {args}" if args else cmd
        return True

    def remove_alias(self, alias: str) -> bool:
        """Remove an alias"""
        return bool(self.aliases.pop(alias.lower().strip(), None))

    async def log(self, *args, **kwargs):
        """Unnecessary placeholder for logging"""

    async def reload_translations(self) -> bool:
        if not await self.translator.init():
            return False

        for module in self.modules:
            try:
                module.config_complete(reload_dynamic_translate=True)
            except Exception as e:
                logger.debug(
                    "Can't complete dynamic translations reload of %s due to %s",
                    module,
                    e,
                )

        return True
