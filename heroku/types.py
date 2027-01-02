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


import ast
import asyncio
import collections
import contextlib
import copy
import functools
import hashlib
import importlib
import importlib.machinery
import importlib.util
import inspect
import logging
import marshal
import os
import re
import sys
import time
import typing
from dataclasses import dataclass, field
from importlib.abc import SourceLoader
from pathlib import Path

from herokutl.hints import EntityLike
from herokutl.tl.functions.account import UpdateNotifySettingsRequest
from herokutl.tl.types import (
    Channel,
    ChannelForbidden,
    ChannelFull,
    InputPeerNotifySettings,
    Message,
    UserFull,
)

from . import version
from ._internal import fetch_text, register_secret
from ._reference_finder import replace_all_refs
from .inline.types import (
    BotInlineCall,
    BotInlineMessage,
    BotMessage,
    HerokuReplyMarkup,
    InlineCall,
    InlineMessage,
    InlineQuery,
    InlineUnit,
)
from .pointers import PointerDict, PointerList

if typing.TYPE_CHECKING:
    from .loader import Modules

__all__ = [
    "JSONSerializable",
    "HerokuReplyMarkup",
    "ListLike",
    "Command",
    "StringLoader",
    "Module",
    "get_commands",
    "get_inline_handlers",
    "get_callback_handlers",
    "BotInlineCall",
    "BotMessage",
    "InlineCall",
    "InlineMessage",
    "InlineQuery",
    "InlineUnit",
    "BotInlineMessage",
    "PointerDict",
    "PointerList",
]

logger = logging.getLogger(__name__)


JSONSerializable = typing.Union[str, int, float, bool, list, dict, None]
ListLike = typing.Union[list, set, tuple]
Command = typing.Callable[..., typing.Awaitable[typing.Any]]


def _get_callable_owner(func: typing.Any) -> typing.Any:
    """Unwrap functools.partial layers and return the bound owner (__self__), if any."""
    while isinstance(func, functools.partial):
        func = func.func
    if func is None:
        return None
    if type(func).__module__.startswith("unittest.mock"):
        return func.__dict__.get("__self__")
    return getattr(func, "__self__", None)


def _get_module_owner(func: typing.Any) -> typing.Any:
    """Return the bound module-like owner of a callable, excluding InlineManager units and classes."""
    owner = _get_callable_owner(func)
    if owner is None or isinstance(owner, (InlineUnit, type)):
        return None
    return owner


def _is_module_unloading(module: typing.Any) -> bool:
    """Return True only when module is explicitly marked as unloading."""
    return module is not None and getattr(module, "_unloading", False) is True


def _spawn_managed_module_task(
    module: typing.Any,
    coro: typing.Awaitable[typing.Any],
    *,
    name: str | None = None,
) -> asyncio.Task | None:
    """Start a task tracked in ``module._managed_tasks`` unless ``module`` is unloading."""
    if _is_module_unloading(module):
        if inspect.iscoroutine(coro):
            coro.close()
        return None

    if not inspect.iscoroutine(coro):
        async def _await_wrapper(awaitable):
            return await awaitable

        coro = _await_wrapper(coro)

    try:
        task = asyncio.create_task(coro, name=name)
    except RuntimeError:
        task = asyncio.ensure_future(coro)

    if module is not None:
        managed = None
        try:
            candidate = module.__dict__.get("_managed_tasks")
            if isinstance(candidate, set):
                managed = candidate
            elif candidate is None:
                managed = set()
                module._managed_tasks = managed
        except (AttributeError, TypeError):
            candidate = getattr(module, "_managed_tasks", None)
            if isinstance(candidate, set):
                managed = candidate
        if managed is not None:
            managed.add(task)
            task.add_done_callback(managed.discard)

    return task


async def _run_managed_module_coro(
    module: typing.Any,
    coro: typing.Awaitable[typing.Any],
) -> typing.Any:
    """Run ``coro`` inside a managed module task so unload cancels it without aborting dispatchers."""
    if _is_module_unloading(module):
        if inspect.iscoroutine(coro):
            coro.close()
        return None
    if module is None:
        return await coro

    task = _spawn_managed_module_task(module, coro)
    if task is None:
        return None

    waiter = asyncio.get_running_loop().create_future()

    def _on_task_done(_task):
        if not waiter.done():
            waiter.set_result(None)

    task.add_done_callback(_on_task_done)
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
                "Managed task %s raised during outer cancellation cleanup",
                task,
            )
        raise

    if task.cancelled():
        return None
    return task.result()

# Persistent bytecode cache for StringLoader. Module sources are
# re-executed on every boot, and compiling the largest ones (up to
# 1.5 MB) costs the better part of a second each. The cache is keyed
# by the source hash and the compile filename, and tagged with the
# interpreter version, so any change to the source or the runtime
# invalidates it automatically. The trust model equals __pycache__:
# only ever load what we ourselves wrote.
_STRINGLOADER_CACHE_VERSION = 1
_PYC_TAG = ":".join(
    (
        sys.implementation.cache_tag,
        str(marshal.version),
        str(_STRINGLOADER_CACHE_VERSION),
    )
)
_STRINGLOADER_CACHE_DIR = (
    Path(
        os.environ.get("RATKO_DATA_ROOT")
        or os.environ.get("HEROKU_DATA_ROOT")
        or (
            "/data"
            if "DOCKER" in os.environ
            else os.path.normpath(
                os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
            )
        )
    )
    / "loaded_modules"
    / "bytecode-cache"
)


def _cached_compile(source: bytes, filename: str):
    """Compile module source, reusing a persisted bytecode cache."""
    digest = hashlib.sha256(source).hexdigest()
    key = hashlib.sha256(f"{_PYC_TAG}:{filename}".encode("utf-8")).hexdigest()
    cache_path = _STRINGLOADER_CACHE_DIR / f"{key}.pyc"

    try:
        cached_tag, cached_digest, code = marshal.loads(cache_path.read_bytes())
        if cached_tag == _PYC_TAG and cached_digest == digest:
            return code
    except (OSError, ValueError, EOFError, TypeError):
        # Cold or corrupted cache entry; recompile below
        pass

    code = compile(source, filename, "exec", dont_inherit=True)

    try:
        _STRINGLOADER_CACHE_DIR.mkdir(parents=True, exist_ok=True)
        tmp_path = cache_path.with_name(f"{cache_path.name}.{os.getpid()}.tmp")
        tmp_path.write_bytes(marshal.dumps((_PYC_TAG, digest, code)))
        os.replace(tmp_path, cache_path)
    except OSError:
        logger.debug("Failed to persist bytecode cache for %s", filename)

    return code


class StringLoader(SourceLoader):
    """Load a python module/file from a string"""

    def __init__(self, data: str | bytes, origin: str):
        self.data = data.encode("utf-8") if isinstance(data, str) else data
        self.origin = origin

    def get_source(self, _=None) -> str:
        return self.data.decode("utf-8")

    def get_code(self, fullname: str):
        return (
            _cached_compile(source, self.origin)
            if (source := self.get_data(fullname))
            else None
        )

    def get_filename(self, *args, **kwargs) -> str:
        return self.origin

    def get_data(self, *args, **kwargs) -> bytes:
        return self.data


class Module:
    strings = {"name": "Unknown"}

    """There is no help for this module"""

    def config_complete(self):
        """Called when module.config is populated"""

    async def client_ready(self):
        """Called after client is ready (after config_loaded)"""

    def internal_init(self):
        """Called after the class is initialized in order to pass the client and db. Do not call it yourself"""
        self.allmodules: "Modules"

        self.db = self.allmodules.db
        self._db = self.allmodules.db
        self.client = self.allmodules.client
        self._client = self.allmodules.client
        self.lookup = self.allmodules.lookup
        self.get_prefix = self.allmodules.get_prefix
        self.get_prefixes = self.allmodules.get_prefixes
        self.inline = self.allmodules.inline
        self.allclients = self.allmodules.allclients
        self.tg_id: int = self._client.tg_id
        self._tg_id: int = self._client.tg_id

    def create_task(self, coroutine, *, name=None):
        """Create a task, which is tracked by the module shutdown machinery"""
        if getattr(self, "_unloading", False):
            coroutine.close()
            raise RuntimeError("Module is unloading")
        if "_managed_tasks" not in self.__dict__:
            self._managed_tasks = set()
        task = asyncio.create_task(coroutine, name=name)
        self._managed_tasks.add(task)
        task.add_done_callback(self._managed_tasks.discard)
        return task

    async def on_unload(self):
        """Called after unloading / reloading module"""

    async def on_dlmod(self):
        """
        Called after the module is first time loaded with .dlmod or .loadmod

        Possible use-cases:
        - Send reaction to author's channel message
        - Create asset folder
        - ...

        ⚠️ Note, that any error there will not interrupt module load, and will just
        send a message to logs with verbosity INFO and exception traceback
        """

    async def invoke(
        self,
        command: str,
        args: str | None = None,
        peer: EntityLike | None = None,
        message: Message | None = None,
        edit: bool = False,
    ) -> Message:
        """
        Invoke another command
        :param command: Command to invoke
        :param args: Arguments to pass to command
        :param peer: Peer to send the command to. If not specified, will send to the current chat
        :param edit: Whether to edit the message
        :returns Message:
        """
        if command not in self.allmodules.commands:
            raise ValueError(f"Command {command} not found")

        if not message and not peer:
            raise ValueError("Either peer or message must be specified")

        cmd = f"{self.get_prefix()}{command} {args or ''}".strip()

        message = (
            (await self._client.send_message(peer, cmd))
            if peer
            else (await (message.edit if edit else message.respond)(cmd))
        )
        await self.allmodules.commands[command](message)
        return message

    @property
    def commands(self) -> dict[str, Command]:
        """List of commands that module supports"""
        return get_commands(self)

    @property
    def heroku_commands(self) -> dict[str, Command]:
        """List of commands that module supports"""
        return get_commands(self)

    @property
    def inline_handlers(self) -> dict[str, Command]:
        """List of inline handlers that module supports"""
        return get_inline_handlers(self)

    @property
    def heroku_inline_handlers(self) -> dict[str, Command]:
        """List of inline handlers that module supports"""
        return get_inline_handlers(self)

    @property
    def callback_handlers(self) -> dict[str, Command]:
        """List of callback handlers that module supports"""
        return get_callback_handlers(self)

    @property
    def heroku_callback_handlers(self) -> dict[str, Command]:
        """List of callback handlers that module supports"""
        return get_callback_handlers(self)

    @property
    def watchers(self) -> dict[str, Command]:
        """List of watchers that module supports"""
        return get_watchers(self)

    @property
    def heroku_watchers(self) -> dict[str, Command]:
        """List of watchers that module supports"""
        return get_watchers(self)

    @commands.setter
    def commands(self, _):
        pass

    @heroku_commands.setter
    def heroku_commands(self, _):
        pass

    @inline_handlers.setter
    def inline_handlers(self, _):
        pass

    @heroku_inline_handlers.setter
    def heroku_inline_handlers(self, _):
        pass

    @callback_handlers.setter
    def callback_handlers(self, _):
        pass

    @heroku_callback_handlers.setter
    def heroku_callback_handlers(self, _):
        pass

    @watchers.setter
    def watchers(self, _):
        pass

    @heroku_watchers.setter
    def heroku_watchers(self, _):
        pass

    async def animate(
        self,
        message: Message | InlineMessage,
        frames: list[str],
        interval: float | int,
        *,
        inline: bool = False,
    ) -> None:
        """
        Animate message
        :param message: Message to animate
        :param frames: A List of strings which are the frames of animation
        :param interval: Animation delay
        :param inline: Whether to use inline bot for animation
        :returns message:

        Please, note that if you set `inline=True`, first frame will be shown with an empty
        button due to the limitations of Telegram API
        """
        from . import utils

        with contextlib.suppress(AttributeError):
            _heroku_client_id_logging_tag = copy.copy(self.client.tg_id)  # noqa: F841

        if interval < 0.1:
            logger.warning(
                "Resetting animation interval to 0.1s, because it may get you in"
                " floodwaits"
            )
            interval = 0.1

        for frame in frames:
            match message:
                case Message() if inline:
                    message = await self.inline.form(
                        message=message,
                        text=frame,
                        reply_markup={"text": "\u0020\u2800", "data": "empty"},
                    )
                case Message():
                    message = await utils.answer(message, frame)
                case InlineMessage() if inline:
                    await message.edit(frame)

            await asyncio.sleep(interval)

        return message

    def get(
        self,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable:
        return self._db.get(self.__class__.__name__, key, default)

    def set(self, key: str, value: JSONSerializable) -> bool:
        self._db.set(self.__class__.__name__, key, value)

    def pointer(
        self,
        key: str,
        default: JSONSerializable | None = None,
        item_type: typing.Any | None = None,
    ) -> JSONSerializable | PointerList | PointerDict:
        return self._db.pointer(self.__class__.__name__, key, default, item_type)

    async def _decline(
        self,
        call: InlineCall,
        channel: EntityLike,
        event: asyncio.Event,
    ):
        from . import utils

        self._db.set(
            "heroku.main",
            "declined_joins",
            list(set(self._db.get("heroku.main", "declined_joins", []) + [channel.id])),
        )
        event.status = False
        event.set()
        await call.edit(
            (
                "✖️ <b>Declined joining <a"
                f' href="https://t.me/{channel.username}">{utils.escape_html(channel.title)}</a></b>'
            ),
            photo="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
        )

    async def request_join(
        self,
        peer: EntityLike,
        reason: str,
        assure_joined: bool | None = False,
    ) -> bool:
        """
        Request to join a channel.
        :param peer: The channel to join.
        :param reason: The reason for joining.
        :param assure_joined: If set, module will not be loaded unless the required channel is joined.
                              ⚠️ Works only in `client_ready`!
                              ⚠️ If user declines to join channel, he will not be asked to
                              join again, so unless he joins it manually, module will not be loaded
                              ever.
        :return: Status of the request.
        :rtype: bool
        :notice: This method will block module loading until the request is approved or declined.
        """
        from . import utils

        channel = await self.client.get_entity(peer)

        match channel:
            case ChannelForbidden():
                if assure_joined:
                    raise LoadError(
                        f"You need to join {channel.title} (@{peer}) in order to use this module, "
                        "but you have been banned there"
                    )
                return False

            case _ if channel.id in self._db.get("heroku.main", "declined_joins", []):
                if assure_joined:
                    raise LoadError(
                        f"You need to join @{channel.username} in order to use this module"
                    )
                return False

            case Channel():
                pass

            case _:
                raise TypeError("`peer` field must be a channel")

        if getattr(channel, "left", True):
            channel = await self.client.force_get_entity(peer)

        if not getattr(channel, "left", True):
            return True

        event = asyncio.Event()
        await self.client(
            UpdateNotifySettingsRequest(
                peer=self.inline.bot_username,
                settings=InputPeerNotifySettings(show_previews=False, silent=False),
            )
        )

        await self.inline.bot.send_photo(
            self.tg_id,
            "https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
            caption=(
                self._client.loader.lookup("translations")
                .strings("requested_join")
                .format(
                    self.__class__.__name__,
                    channel.username,
                    utils.escape_html(channel.title),
                    utils.escape_html(reason),
                )
            ),
            reply_markup=self.inline.generate_markup(
                [
                    {
                        "text": "💫 Approve",
                        "callback": self.lookup("LoaderMod").approve_internal,
                        "args": (channel, event),
                    },
                    {
                        "text": "✖️ Decline",
                        "callback": self._decline,
                        "args": (channel, event),
                    },
                ]
            ),
        )

        self.heroku_wait_channel_approve = (
            self.__class__.__name__,
            channel,
            reason,
        )
        event.status = False
        await event.wait()

        with contextlib.suppress(AttributeError):
            delattr(self, "heroku_wait_channel_approve")

        if assure_joined and not event.status:
            raise LoadError(
                f"You need to join @{channel.username} in order to use this module"
            )

        return event.status

    async def import_lib(
        self,
        url: str,
        *,
        suspend_on_error: bool | None = False,
        _did_requirements: bool = False,
    ) -> "Library":
        """
        Import library from url and register it in :obj:`Modules`
        :param url: Url to import
        :param suspend_on_error: Will raise :obj:`loader.SelfSuspend` if library can't be loaded
        :return: :obj:`Library`
        :raise: SelfUnload if :attr:`suspend_on_error` is True and error occurred
        :raise: HTTPError if library is not found
        :raise: ImportError if library doesn't have any class which is a subclass of :obj:`loader.Library`
        :raise: ImportError if library name doesn't end with `Lib`
        :raise: RuntimeError if library throws in :method:`init`
        :raise: RuntimeError if library classname exists in :obj:`Modules`.libraries
        """

        from . import utils  # Avoiding circular import
        from .loader import USER_INSTALL, parse_pip_requirements
        from .translations import Strings

        def _raise(e: Exception):
            if suspend_on_error:
                raise SelfSuspend("Required library is not available or is corrupted.")

            raise e

        if not utils.check_url(url):
            _raise(ValueError("Invalid url for library"))

        code = await utils.run_sync(fetch_text, url)

        if ver_match := re.search(
            r"#[ \t]*scope:[ \t]*heroku_min[ \t]+(\d+(?:\.\d+)+)", code
        ):
            ver_parts = tuple(map(int, ver_match.group(1).split(".")))
            ver = (*ver_parts, 0) if len(ver_parts) == 2 else ver_parts

            if version.__version__ < ver:
                _raise(
                    RuntimeError(
                        f"Library requires Ratko version {'.'.join(map(str, ver))}+"
                    )
                )

        module = f"heroku.libraries.{url.replace('%', '%%').replace('.', '%d')}"
        origin = f"<library {url}>"

        spec = importlib.machinery.ModuleSpec(
            module,
            StringLoader(code, origin),
            origin=origin,
        )
        try:
            instance = importlib.util.module_from_spec(spec)
            sys.modules[module] = instance
            spec.loader.exec_module(instance)
        except ImportError as e:
            logger.info(
                "Library loading failed, attemping dependency installation (%s)",
                e.name,
            )
            # Let's try to reinstall dependencies
            requirements = parse_pip_requirements(code)
            if not requirements:
                logger.warning(
                    "No valid pip packages specified in code, attemping"
                    " installation from error"
                )
                requirements = [e.name] if e.name else []

            logger.debug("Installing requirements: %s", requirements)

            if not requirements or _did_requirements:
                _raise(e)

            is_venv = (
                sys.prefix != getattr(sys, "base_prefix", sys.prefix)
                or hasattr(sys, "real_prefix")
                or "VIRTUAL_ENV" in os.environ
            )
            need_user_flag = USER_INSTALL and not is_venv

            utils.ensure_child_watcher()
            pip = await asyncio.create_subprocess_exec(
                sys.executable,
                "-m",
                "pip",
                "install",
                "--upgrade",
                "-q",
                "--disable-pip-version-check",
                "--no-warn-script-location",
                *(["--user"] if need_user_flag else []),
                *requirements,
            )

            rc = await pip.wait()

            if rc != 0:
                _raise(e)

            importlib.invalidate_caches()

            kwargs = utils.get_kwargs()
            kwargs["_did_requirements"] = True

            return await self.import_lib(**kwargs)  # Try again

        lib_classes = [
            value
            for value in vars(instance).values()
            if inspect.isclass(value)
            and value is not Library
            and issubclass(value, Library)
        ]
        lib_cls = next(
            (value for value in lib_classes if value.__module__ == module),
            lib_classes[0] if lib_classes else None,
        )
        lib_obj = lib_cls() if lib_cls is not None else None

        if not lib_obj:
            _raise(ImportError("Invalid library. No class found"))

        if not lib_obj.__class__.__name__.endswith("Lib"):
            _raise(
                ImportError(
                    "Invalid library. Classname {} does not end with 'Lib'".format(
                        lib_obj.__class__.__name__
                    )
                )
            )

        lib_obj.source_url = url.strip("/")
        lib_obj.allmodules = self.allmodules
        lib_obj.internal_init()

        new_ver = getattr(lib_obj, "version", None)
        new_is_tuple = isinstance(new_ver, tuple)
        for old_lib in self.allmodules.libraries:
            if old_lib.name != lib_obj.name:
                continue
            old_ver = getattr(old_lib, "version", None)
            old_is_tuple = isinstance(old_ver, tuple)
            if not old_is_tuple and not new_is_tuple:
                use_existing = True
            elif old_is_tuple and not new_is_tuple:
                use_existing = True
            elif not old_is_tuple and new_is_tuple:
                use_existing = False
            else:
                try:
                    use_existing = old_ver >= new_ver
                except TypeError:
                    use_existing = tuple(str(p) for p in old_ver) >= tuple(
                        str(p) for p in new_ver
                    )
            if use_existing:
                logger.debug("Using existing instance of library %s", old_lib.name)
                return old_lib

        if hasattr(lib_obj, "init"):
            if not callable(lib_obj.init):
                _raise(ValueError("Library init() must be callable"))

            try:
                await lib_obj.init()
            except Exception:
                _raise(RuntimeError("Library init() failed"))

        if hasattr(lib_obj, "config"):
            if not isinstance(lib_obj.config, LibraryConfig):
                _raise(
                    RuntimeError("Library config must be a `LibraryConfig` instance")
                )

            libcfg = lib_obj.db.get(
                lib_obj.__class__.__name__,
                "__config__",
                {},
            )

            for conf in lib_obj.config:
                with contextlib.suppress(Exception):
                    lib_obj.config.set_no_raise(
                        conf,
                        (
                            libcfg[conf]
                            if conf in libcfg
                            else os.environ.get(f"{lib_obj.__class__.__name__}.{conf}")
                            or lib_obj.config.getdef(conf)
                        ),
                    )

        if hasattr(lib_obj, "strings"):
            lib_obj.strings = Strings(lib_obj, self.translator)

        lib_obj.translator = self.translator

        for old_lib in self.allmodules.libraries:
            if old_lib.name == lib_obj.name:
                if hasattr(old_lib, "on_lib_update") and callable(
                    old_lib.on_lib_update
                ):
                    await old_lib.on_lib_update(lib_obj)

                replace_all_refs(old_lib, lib_obj)
                logger.debug(
                    "Replacing existing instance of library %s with updated object",
                    lib_obj.name,
                )
                return lib_obj

        self.allmodules.libraries += [lib_obj]
        return lib_obj


class Library:
    """All external libraries must have a class-inheritant from this class"""

    def internal_init(self):
        self.name = self.__class__.__name__
        self.db = self.allmodules.db
        self._db = self.allmodules.db
        self.client = self.allmodules.client
        self._client = self.allmodules.client
        self.tg_id = self._client.tg_id
        self._tg_id = self._client.tg_id
        self.lookup = self.allmodules.lookup
        self.get_prefix = self.allmodules.get_prefix
        self.get_prefixes = self.allmodules.get_prefixes
        self.inline = self.allmodules.inline
        self.allclients = self.allmodules.allclients

    def _lib_get(
        self,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable:
        return self._db.get(self.__class__.__name__, key, default)

    def _lib_set(self, key: str, value: JSONSerializable) -> bool:
        self._db.set(self.__class__.__name__, key, value)

    def _lib_pointer(
        self,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable | PointerDict | PointerList:
        return self._db.pointer(self.__class__.__name__, key, default)


class LoadError(Exception):
    """Tells user, why your module can't be loaded, if raised in `client_ready`"""

    def __init__(self, error_message: str):  # skipcq: PYL-W0231
        self._error = error_message

    def __str__(self) -> str:
        return self._error


class CoreOverwriteError(LoadError):
    """Is being raised when core module or command is overwritten"""

    def __init__(
        self,
        module: str | None = None,
        command: str | None = None,
    ):
        self.type = "module" if module else "command"
        self.target = module or command
        super().__init__(str(self))

    def __str__(self) -> str:
        return (
            f"{'Module' if self.type == 'module' else 'command'} {self.target} will not"
            " be overwritten, because it's core"
        )


class CoreUnloadError(Exception):
    """Is being raised when user tries to unload core module"""

    def __init__(self, module: str):
        self.module = module
        super().__init__()

    def __str__(self) -> str:
        return f"Module {self.module} will not be unloaded, because it's core"


class SelfUnload(Exception):
    """Silently unloads module, if raised in `client_ready`"""

    def __init__(self, error_message: str = ""):
        super().__init__()
        self._error = error_message

    def __str__(self) -> str:
        return self._error


class SelfSuspend(Exception):
    """
    Silently suspends module, if raised in `client_ready`
    Commands and watcher will not be registered if raised
    Module won't be unloaded from db and will be unfreezed after restart, unless
    the exception is raised again
    """

    def __init__(self, error_message: str = ""):
        super().__init__()
        self._error = error_message

    def __str__(self) -> str:
        return self._error


class InlineDownError(AttributeError):
    """
    Is being raised on access to `self.inline.bot`, when the inline bot isn't running
    Subclasses `AttributeError`, so `getattr(self.inline, "bot", None)` still works
    """

    def __init__(self):
        super().__init__(
            "Inline bot isn't running: it failed to initialize or hasn't started"
            " yet. Check the logs for the reason"
        )


class StopLoop(Exception):
    """Stops the loop, in which is raised"""


class ModuleConfig(dict):
    """Stores config for modules and apparently libraries"""

    def __init__(self, *entries: typing.Union[str, "ConfigValue", "ConfigCategory"]):
        self._option_categories: dict[str, str] = dict()
        self._categories: dict[str, "ConfigCategory"] = dict()

        if all(isinstance(entry, (ConfigValue, ConfigCategory)) for entry in entries):
            # New config format processing
            self._config = {}
            for entry in entries:
                if isinstance(entry, ConfigCategory):
                    self._categories[entry.name] = entry
                    for cv in entry:
                        self._config[cv.option] = cv
                        self._option_categories[cv.option] = entry.name
                else:
                    self._config[entry.option] = entry
        else:
            # Legacy config processing
            keys = []
            values = []
            defaults = []
            docstrings = []
            for i, entry in enumerate(entries):
                if i % 3 == 0:
                    keys += [entry]
                elif i % 3 == 1:
                    values += [entry]
                    defaults += [entry]
                else:
                    docstrings += [entry]

            self._config = {
                key: ConfigValue(option=key, default=default, doc=doc)
                for key, default, doc in zip(keys, defaults, docstrings)
            }

        super().__init__(
            {option: config.value for option, config in self._config.items()}
        )

    def getdoc(self, key: str, message: Message | None = None) -> str:
        """Get the documentation by key"""
        ret = self._config[key].doc

        if callable(ret):
            try:
                # Compatibility tweak
                # does nothing in Heroku
                ret = ret(message)
            except Exception:
                ret = ret()

        return ret

    def getdef(self, key: str) -> str:
        """Get the default value by key"""
        return self._config[key].default

    def get_category(self, key: str) -> typing.Optional["ConfigCategory"]:
        cat_name = self._option_categories.get(key)
        return self._categories.get(cat_name) if cat_name else None

    def grouped_options(
        self,
    ) -> "collections.OrderedDict[str | None, list[str]]":
        result = collections.OrderedDict()
        for option in self._config:
            cat = self._option_categories.get(option)
            result.setdefault(cat, []).append(option)
        return result

    def __setitem__(self, key: str, value: typing.Any):
        self._config[key].value = value
        super().__setitem__(key, value)

    def set_no_raise(self, key: str, value: typing.Any):
        self._config[key].set_no_raise(value)
        super().__setitem__(key, value)

    def __getitem__(self, key: str) -> typing.Any:
        try:
            return self._config[key].value
        except KeyError:
            return None

    def reload(self):
        for key in self._config:
            super().__setitem__(key, self._config[key].value)

    def change_validator(
        self,
        key: str,
        validator: typing.Callable[[JSONSerializable], JSONSerializable],
    ):
        self._config[key].validator = validator


LibraryConfig = ModuleConfig


class _Placeholder:
    """Placeholder to determine if the default value is going to be set"""


async def wrap(func: typing.Callable[[], typing.Awaitable]) -> typing.Any:
    with contextlib.suppress(Exception):
        return await func()


def syncwrap(func: typing.Callable[[], typing.Any]) -> typing.Any:
    with contextlib.suppress(Exception):
        return func()


@dataclass(repr=True)
class ConfigValue:
    option: str
    default: typing.Any = None
    doc: typing.Callable[[], str] | str = "No description"
    value: typing.Any = field(default_factory=_Placeholder)
    validator: None | (typing.Callable[[JSONSerializable], JSONSerializable]) = None
    on_change: None | (typing.Callable[[], typing.Awaitable] | typing.Callable) = None
    folder: str | None = None

    def __post_init__(self):
        if isinstance(self.value, _Placeholder):
            self.value = self.default

    def set_no_raise(self, value: typing.Any) -> bool:
        """
        Sets the config value w/o ValidationError being raised
        Should not be used uninternally
        """
        return self.__setattr__("value", value, ignore_validation=True)

    def __setattr__(
        self,
        key: str,
        value: typing.Any,
        *,
        ignore_validation: bool = False,
    ):
        if key == "value":
            if getattr(self.validator, "internal_id", None) == "Hidden":
                register_secret(value)
                register_secret(self.default)
            if isinstance(value, str):
                try:
                    value = ast.literal_eval(value)
                except Exception:
                    pass

            # Convert value to list if it's tuple just not to mess up
            # with json convertations
            if isinstance(value, (set, tuple)):
                value = list(value)

            if isinstance(value, list):
                value = [
                    item.strip() if isinstance(item, str) else item for item in value
                ]

            if self.validator is not None:
                if value is not None:
                    validators = sys.modules.get("heroku.validators")
                    if validators is None:
                        from . import validators

                    try:
                        value = self.validator.validate(value)
                    except validators.ValidationError as e:
                        if not ignore_validation:
                            if (
                                getattr(self.validator, "internal_id", None)
                                == "Hidden"
                            ):
                                raise validators.ValidationError(
                                    "Invalid value for a hidden setting"
                                ) from None
                            raise e

                        logger.debug(
                            "Config value was broken (%s), so it was reset to %s",
                            value,
                            self.default,
                        )

                        value = self.default
                else:
                    match self.validator.internal_id:
                        case "String":
                            default_val = ""
                        case "Integer":
                            default_val = 0
                        case "Boolean":
                            default_val = False
                        case "Series":
                            default_val = []
                        case "Float":
                            default_val = 0.0
                        case _:
                            default_val = None

                    if default_val is not None:
                        logger.debug(
                            "Config value was None, so it was reset to %s",
                            default_val,
                        )
                        value = default_val

            # This attribute will tell the `Loader` to save this value in db
            self._save_marker = True
            if getattr(self.validator, "internal_id", None) == "Hidden":
                register_secret(value)

        object.__setattr__(self, key, value)

        if key == "value" and not ignore_validation and callable(self.on_change):
            owner = _get_callable_owner(self.on_change)
            if _is_module_unloading(owner):
                return
            if inspect.iscoroutinefunction(self.on_change):
                if owner is not None and (
                    isinstance(owner, Module)
                    or hasattr(owner, "_managed_tasks")
                    or hasattr(owner, "_unloading")
                ):
                    _spawn_managed_module_task(owner, wrap(self.on_change))
                else:
                    asyncio.ensure_future(wrap(self.on_change))
            else:
                syncwrap(self.on_change)


class ConfigCategory(list):
    def __init__(
        self,
        name: str,
        *config_values: ConfigValue,
        doc: typing.Callable[[], str] | str | "ConfigValue" = "No description",
    ):
        super().__init__(config_values)
        self.name = str(name)
        self.doc = doc

    def getdoc(self) -> str:
        if callable(self.doc):
            try:
                return self.doc()
            except Exception:
                return "No description"
        return self.doc

    @property
    def _config_values(self) -> tuple[ConfigValue, ...]:
        return tuple(self)


_MEMBER_MISSING = object()
_FUNCTION_TYPE = type(lambda: None)


def _get_members(
    mod: Module,
    ending: str,
    attribute: str | None = None,
    strict: bool = False,
) -> dict:
    """Get method of module, which end with ending"""
    cls = type(mod)
    inst_dict = getattr(mod, "__dict__", None)
    ending_len = len(ending)
    func_type = _FUNCTION_TYPE

    if inst_dict is not None and cls.__dir__ is object.__dir__:
        seen = set()
        found = []

        # Class hierarchy (skipping `object`, which has no module handlers)
        for base in cls.__mro__:
            if base is object:
                break
            for method_name, cls_attr in base.__dict__.items():
                if method_name in seen:
                    continue
                seen.add(method_name)
                if isinstance(cls_attr, property):
                    continue
                matches = (
                    method_name == ending if strict else method_name.endswith(ending)
                )
                if type(cls_attr) is func_type and method_name not in inst_dict:
                    if not matches and not (
                        attribute and getattr(cls_attr, attribute, False)
                    ):
                        continue
                    member = cls_attr.__get__(mod, cls)
                else:
                    member = getattr(mod, method_name)
                    if not callable(member):
                        continue
                    if not matches and not (
                        attribute and getattr(member, attribute, False)
                    ):
                        continue
                found.append((method_name, matches, member))

        # Instance-only attributes (dynamically assigned callables)
        for method_name, member in inst_dict.items():
            if method_name in seen:
                continue
            if not callable(member):
                continue
            matches = (
                method_name == ending if strict else method_name.endswith(ending)
            )
            if not matches and not (attribute and getattr(member, attribute, False)):
                continue
            found.append((method_name, matches, member))

        if len(found) > 1:
            found.sort(key=lambda item: item[0])
        return {
            (
                method_name[:-ending_len] if (matches and ending_len) else method_name
            ).lower(): member
            for method_name, matches, member in found
        }

    missing = _MEMBER_MISSING
    result = {}
    for method_name in dir(mod):
        cls_attr = getattr(cls, method_name, missing)
        if isinstance(cls_attr, property):
            continue
        matches = method_name == ending if strict else method_name.endswith(ending)
        member = getattr(mod, method_name)
        if not callable(member):
            continue
        if not matches and not (attribute and getattr(member, attribute, False)):
            continue
        key = (
            method_name[:-ending_len] if (matches and ending_len) else method_name
        ).lower()
        result[key] = member
    return result


class CacheRecordEntity:
    def __init__(
        self,
        hashable_entity: "Hashable",  # type: ignore  # noqa: F821
        resolved_entity: EntityLike,
        exp: int,
    ):
        # The entity is stored as-is: every read hands out a shallow clone
        # (see CustomTelegramClient.get_entity), so the cached object is
        # never exposed directly. Previously it was deepcopied here AND
        # again on return, copying every resolved entity twice.
        self.entity = resolved_entity
        self._hashable_entity = hashable_entity
        self._exp = round(time.time() + exp)
        self.ts = time.time()

    @property
    def expired(self) -> bool:
        return self._exp < time.time()

    def __eq__(self, record: "CacheRecordEntity") -> bool:
        return hash(record) == hash(self)

    def __hash__(self) -> int:
        return hash(self._hashable_entity)

    def __str__(self) -> str:
        return f"CacheRecordEntity of {self.entity}"

    def __repr__(self) -> str:
        return (
            f"CacheRecordEntity(entity={type(self.entity).__name__}(...),"
            f" exp={self._exp})"
        )


class CacheRecordPerms:
    def __init__(
        self,
        hashable_entity: "Hashable",  # type: ignore  # noqa: F821
        hashable_user: "Hashable",  # type: ignore  # noqa: F821
        resolved_perms: EntityLike,
        exp: int,
    ):
        # Stored as-is; every read returns a shallow clone (see
        # CustomTelegramClient.get_perms_cached). Previously the perms
        # object was deepcopied here AND again on return, plus two more
        # deepcopies of the plain int keys.
        self.perms = resolved_perms
        self._hashable_entity = hashable_entity
        self._hashable_user = hashable_user
        self._exp = round(time.time() + exp)
        self.ts = time.time()

    @property
    def expired(self) -> bool:
        return self._exp < time.time()

    def __eq__(self, record: "CacheRecordPerms") -> bool:
        return hash(record) == hash(self)

    def __hash__(self) -> int:
        return hash((self._hashable_entity, self._hashable_user))

    def __str__(self) -> str:
        return f"CacheRecordPerms of {self.perms}"

    def __repr__(self) -> str:
        return (
            f"CacheRecordPerms(perms={type(self.perms).__name__}(...), exp={self._exp})"
        )


class CacheRecordFullChannel:
    def __init__(self, channel_id: int, full_channel: ChannelFull, exp: int):
        self.channel_id = channel_id
        self.full_channel = full_channel
        self._exp = round(time.time() + exp)
        self.ts = time.time()

    @property
    def expired(self) -> bool:
        return self._exp < time.time()

    def __eq__(self, record: "CacheRecordFullChannel") -> bool:
        return hash(record) == hash(self)

    def __hash__(self) -> int:
        return hash(self.channel_id)

    def __str__(self) -> str:
        return f"CacheRecordFullChannel of {self.channel_id}"

    def __repr__(self) -> str:
        return (
            f"CacheRecordFullChannel(channel_id={self.channel_id}(...),"
            f" exp={self._exp})"
        )


class CacheRecordFullUser:
    def __init__(self, user_id: int, full_user: UserFull, exp: int):
        self.user_id = user_id
        self.full_user = full_user
        self._exp = round(time.time() + exp)
        self.ts = time.time()

    @property
    def expired(self) -> bool:
        return self._exp < time.time()

    def __eq__(self, record: "CacheRecordFullUser") -> bool:
        return hash(record) == hash(self)

    def __hash__(self) -> int:
        return hash(self.user_id)

    def __str__(self) -> str:
        return f"CacheRecordFullUser of {self.user_id}"

    def __repr__(self) -> str:
        return f"CacheRecordFullUser(user_id={self.user_id}(...), exp={self._exp})"


def get_commands(mod: Module) -> dict:
    """Introspect the module to get its commands"""
    return _get_members(mod, "cmd", "is_command")


def get_inline_handlers(mod: Module) -> dict:
    """Introspect the module to get its inline handlers"""
    return _get_members(mod, "_inline_handler", "is_inline_handler")


def get_callback_handlers(mod: Module) -> dict:
    """Introspect the module to get its callback handlers"""
    return _get_members(mod, "_callback_handler", "is_callback_handler")


def get_watchers(mod: Module) -> dict:
    """Introspect the module to get its watchers"""
    return _get_members(
        mod,
        "watcher",
        "is_watcher",
        strict=True,
    )
