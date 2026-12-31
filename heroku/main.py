"""Main script, where all the fun starts"""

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

import argparse
import asyncio
import collections
import contextlib
import importlib
import inspect
import json
import logging
import os
import random
import shutil
import signal
import sqlite3
import string
import sys
import tempfile
import typing
from getpass import getpass
from pathlib import Path

from herokutl import events
from herokutl.errors import (
    ApiIdInvalidError,
    AuthKeyDuplicatedError,
    FloodWaitError,
    PasswordHashInvalidError,
    PhoneNumberInvalidError,
    SessionPasswordNeededError,
)
from herokutl.errors.rpcerrorlist import (
    AuthKeyUnregisteredError,
    YouBlockedUserError,
)
from herokutl.network.connection import (
    ConnectionTcpFull,
    ConnectionTcpMTProxyRandomizedIntermediate,
)
from herokutl.password import compute_check
from herokutl.sessions import MemorySession, SQLiteSession, StringSession
from herokutl.tl.functions.account import GetPasswordRequest
from herokutl.tl.functions.auth import CheckPasswordRequest
from herokutl.tl.functions.contacts import UnblockRequest

from . import database, loader, utils, version
from ._internal import (
    install_task_tracking,
    print_banner,
    register_secret,
    register_secrets,
    restart,
    run_exit_flushers,
)
from .dispatcher import CommandDispatcher
from .logo import build_startup_logo
from .progresslive import StartupLiveDisplay
from .qr import QRCode
from .secure import patcher
from .tl_cache import CustomTelegramClient
from .translations import Translator
from .version import __version__

BASE_DIR = (
    os.environ.get("RATKO_DATA_ROOT")
    or os.environ.get("HEROKU_DATA_ROOT")
    or (
        "/data"
        if "DOCKER" in os.environ
        else os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    )
)

BASE_PATH = Path(BASE_DIR)
CONFIG_PATH = BASE_PATH / "config.json"
SESSIONS_DIR = os.path.join(BASE_DIR, "sessions")
_CONFIG_CACHE: dict | None = None
_CONFIG_MTIME_NS: int | None = None

# fmt: off
LATIN_MOCK = [
    "Amor", "Arbor", "Astra", "Aurum", "Bellum", "Caelum",
    "Calor", "Candor", "Carpe", "Celer", "Certo", "Cibus",
    "Civis", "Clemens", "Coetus", "Cogito", "Conexus",
    "Consilium", "Cresco", "Cura", "Cursus", "Decus",
    "Deus", "Dies", "Digitus", "Discipulus", "Dominus",
    "Donum", "Dulcis", "Durus", "Elementum", "Emendo",
    "Ensis", "Equus", "Espero", "Fidelis", "Fides",
    "Finis", "Flamma", "Flos", "Fortis", "Frater", "Fuga",
    "Fulgeo", "Genius", "Gloria", "Gratia", "Gravis",
    "Habitus", "Honor", "Hora", "Ignis", "Imago",
    "Imperium", "Inceptum", "Infinitus", "Ingenium",
    "Initium", "Intra", "Iunctus", "Iustitia", "Labor",
    "Laurus", "Lectus", "Legio", "Liberi", "Libertas",
    "Lumen", "Lux", "Magister", "Magnus", "Manus",
    "Memoria", "Mens", "Mors", "Mundo", "Natura",
    "Nexus", "Nobilis", "Nomen", "Novus", "Nox",
    "Oculus", "Omnis", "Opus", "Orbis", "Ordo", "Os",
    "Pax", "Perpetuus", "Persona", "Petra", "Pietas",
    "Pons", "Populus", "Potentia", "Primus", "Proelium",
    "Pulcher", "Purus", "Quaero", "Quies", "Ratio",
    "Regnum", "Sanguis", "Sapientia", "Sensus", "Serenus",
    "Sermo", "Signum", "Sol", "Solus", "Sors", "Spes",
    "Spiritus", "Stella", "Summus", "Teneo", "Terra",
    "Tigris", "Trans", "Tribuo", "Tristis", "Ultimus",
    "Unitas", "Universus", "Uterque", "Valde", "Vates",
    "Veritas", "Verus", "Vester", "Via", "Victoria",
    "Vita", "Vox", "Vultus", "Zephyrus", "Bimbalas", "Nywuctuu",
    "Anyone", "Draher", "Hackimo", "Silvyr",

]
# fmt: on


def generate_app_name() -> str:
    """
    Generate random app name
    :return: Random app name
    :example: "Cresco Cibus Consilium"
    """
    return " ".join(random.choices(LATIN_MOCK, k=3))


PREMIUM_BOT_USERNAME_ENDINGS = ("agent", "ai", "app", "game", "gay")


def normalize_inline_bot_username(username: str) -> str | None:
    username = username.strip().lstrip("@")
    lower = username.lower()
    if (
        not 5 <= len(username) <= 32
        or not username[0].isalpha()
        or not (lower.endswith("bot") or lower.endswith(PREMIUM_BOT_USERNAME_ENDINGS))
        or any(
            char not in (string.ascii_letters + string.digits + "_")
            for char in username
        )
    ):
        return None

    return username


def generate_inline_bot_username() -> str:
    return f"{random.choice(LATIN_MOCK)}_{utils.rand(6)}_bot"


def get_app_name() -> str:
    """
    Generates random app name or gets the saved one of present
    :return: App name
    :example: "Cresco Cibus Consilium"
    """
    app_name = get_config_key("app_name")
    if app_name and app_name.strip().lower() == "ratko ratko ratko":
        app_name = None

    if not app_name:
        app_name = generate_app_name()
        save_config_key("app_name", app_name)

    return app_name


def generate_random_system_version():
    """
    Generates a random system version string similar to those used by Windows or Linux.

    This function generates a random version string that follows the format used by operating systems
    like Windows or Linux. The version string includes the major version, minor version, patch number,
    and build number, each of which is randomly generated within specified ranges. Additionally, it
    includes a random operating system name and version.

    :return: A randomly generated system version string.
    :example: "Windows 10.0.19042.1234" or "Ubuntu 20.04.19042.1234"
    """
    os_choices = [
        ("Windows", "3.1"),
        ("Windows", "95"),
        ("Windows", "98"),
        ("Windows", "ME"),
        ("Windows", "NT 4.0"),
        ("Windows", "2000"),
        ("Windows", "XP"),
        ("Windows", "Server 2003"),
        ("Windows", "Vista"),
        ("Windows", "7"),
        ("Windows", "8"),
        ("Windows", "8.1"),
        ("Windows", "10"),
        ("Windows", "11"),
        ("Windows", "Server 2016"),
        ("Windows", "Server 2019"),
        ("Windows", "Server 2022"),
        ("macOS", "10.9 Mavericks"),
        ("macOS", "10.10 Yosemite"),
        ("macOS", "10.11 El Capitan"),
        ("macOS", "10.12 Sierra"),
        ("macOS", "10.13 High Sierra"),
        ("macOS", "10.14 Mojave"),
        ("macOS", "10.15 Catalina"),
        ("macOS", "11 Big Sur"),
        ("macOS", "12 Monterey"),
        ("macOS", "13 Ventura"),
        ("macOS", "14 Sonoma"),
        ("iOS", "12.5.7"),
        ("iOS", "13.7"),
        ("iOS", "14.8"),
        ("iOS", "15.7"),
        ("iOS", "16.6"),
        ("iOS", "17.4"),
        ("iPadOS", "16.4"),
        ("Android", "4.4 KitKat"),
        ("Android", "5.0 Lollipop"),
        ("Android", "6.0 Marshmallow"),
        ("Android", "7.0 Nougat"),
        ("Android", "8.0 Oreo"),
        ("Android", "9 Pie"),
        ("Android", "10"),
        ("Android", "11"),
        ("Android", "12"),
        ("Android", "13"),
        ("Android", "14"),
        ("Android", "15"),
        ("Android", "16"),
        ("ChromeOS", "89"),
        ("ChromeOS", "96"),
        ("ChromeOS", "100"),
        ("ChromeOS", "110"),
        ("Ubuntu", "14.04"),
        ("Ubuntu", "16.04"),
        ("Ubuntu", "18.04"),
        ("Ubuntu", "19.10"),
        ("Ubuntu", "20.04"),
        ("Ubuntu", "21.04"),
        ("Ubuntu", "21.10"),
        ("Ubuntu", "22.04"),
        ("Ubuntu", "22.10"),
        ("Ubuntu", "23.04"),
        ("Ubuntu", "23.10"),
        ("Ubuntu", "24.04"),
        ("Debian", "7 wheezy"),
        ("Debian", "8 jessie"),
        ("Debian", "9 stretch"),
        ("Debian", "10 buster"),
        ("Debian", "11 bullseye"),
        ("Debian", "12 bookworm"),
        ("Fedora", "28"),
        ("Fedora", "29"),
        ("Fedora", "30"),
        ("Fedora", "31"),
        ("Fedora", "32"),
        ("Fedora", "33"),
        ("Fedora", "34"),
        ("Fedora", "35"),
        ("Fedora", "36"),
        ("Fedora", "37"),
        ("Fedora", "38"),
        ("Fedora", "39"),
        ("CentOS", "6"),
        ("CentOS", "7"),
        ("CentOS", "8"),
        ("CentOS Stream", "8"),
        ("CentOS Stream", "9"),
        ("AlmaLinux", "8.6"),
        ("AlmaLinux", "9.1"),
        ("Rocky Linux", "8.6"),
        ("Rocky Linux", "9.0"),
        ("Arch Linux", "rolling-2021.05.01"),
        ("Arch Linux", "rolling-2022.11.01"),
        ("Manjaro", "21.0"),
        ("Manjaro", "22.0"),
        ("Linux Mint", "18 Sarah"),
        ("Linux Mint", "19 Tara"),
        ("Linux Mint", "20 Ulyana"),
        ("Linux Mint", "21 Vanessa"),
        ("elementary OS", "5 Hera"),
        ("elementary OS", "6 Odin"),
        ("Pop!_OS", "20.04"),
        ("Pop!_OS", "22.04"),
        ("openSUSE Leap", "15.0"),
        ("openSUSE Leap", "15.3"),
        ("SUSE Enterprise", "15 SP1"),
        ("FreeBSD", "11.4"),
        ("FreeBSD", "12.3"),
        ("FreeBSD", "13.0"),
        ("FreeBSD", "14.0"),
        ("OpenBSD", "6.7"),
        ("OpenBSD", "7.0"),
        ("NetBSD", "9.2"),
        ("Solaris", "10"),
        ("Solaris", "11.4"),
        ("Haiku", "R1/beta3"),
        ("BeOS", "R5"),
        ("MorphOS", "3.18"),
        ("AROS", "2019"),
        ("ReactOS", "0.4.13"),
        ("QNX", "7.0"),
        ("Tizen", "5.5"),
        ("HarmonyOS", "2.0"),
        ("KaiOS", "2.5"),
        ("Raspberry Pi OS", "9 stretch"),
        ("Raspberry Pi OS", "10 buster"),
        ("Raspberry Pi OS", "11 bullseye"),
        ("Puppy Linux", "9.5"),
        ("Alpine Linux", "3.18.0"),
        ("Gentoo", "2023.0"),
        ("Slackware", "14.2"),
        ("TV OS", "Samsung Tizen 6"),
        ("Amazon Fire OS", "7"),
        ("MS-DOS", "6.22"),
        ("AmigaOS", "3.1"),
        ("Commodore", "64 OS"),
    ]
    os_name, os_version = random.choice(os_choices)

    version = f"{os_name} {os_version}"
    return version


def run_config():
    """Load configurator.py"""
    from . import configurator

    return configurator.api_config(None)


def _read_config() -> dict:
    global _CONFIG_CACHE, _CONFIG_MTIME_NS

    try:
        stat = CONFIG_PATH.stat()
    except FileNotFoundError:
        _CONFIG_CACHE = {}
        _CONFIG_MTIME_NS = None
        return {}

    if _CONFIG_CACHE is not None and _CONFIG_MTIME_NS == stat.st_mtime_ns:
        return _CONFIG_CACHE

    _CONFIG_CACHE = json.loads(CONFIG_PATH.read_text())
    register_secrets(_CONFIG_CACHE)
    _CONFIG_MTIME_NS = stat.st_mtime_ns
    return _CONFIG_CACHE


def _atomic_write_text(path: Path, content: str | bytes) -> None:
    if path.is_symlink():
        raise ValueError("Refusing to write private data through a symlink")

    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        dir=path.parent,
        prefix=f".{path.name}.",
        suffix=".tmp",
    )
    temporary = Path(temporary_name)
    try:
        if isinstance(content, bytes):
            # Bytes are written verbatim (already-encoded payloads, e.g. orjson)
            file = os.fdopen(descriptor, "wb")
        else:
            file = os.fdopen(descriptor, "w", encoding="utf-8")
        with file:
            file.write(content)
            file.flush()
            os.fsync(file.fileno())
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
        if hasattr(os, "O_DIRECTORY"):
            directory = os.open(path.parent, os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
    finally:
        temporary.unlink(missing_ok=True)


def get_config_key(key: str) -> str | bool:
    """
    Parse and return key from config
    :param key: Key name in config
    :return: Value of config key or `False`, if it doesn't exist
    """
    try:
        return _read_config().get(key, False)
    except FileNotFoundError:
        return False


def save_config_key(key: str, value: str) -> bool:
    """
    Save `key` with `value` to config
    :param key: Key name in config
    :param value: Desired value in config
    :return: `True` on success, otherwise `False`
    """
    global _CONFIG_CACHE, _CONFIG_MTIME_NS

    try:
        # Try to open our newly created json config
        config = _read_config().copy()
    except FileNotFoundError:
        # If it doesn't exist, just default config to none
        # It won't cause problems, bc after new save
        # we will create new one
        config = {}

    # Assign config value
    config[key] = value
    # And save config
    register_secrets(config)
    _atomic_write_text(CONFIG_PATH, json.dumps(config, indent=4))
    _CONFIG_CACHE = config
    _CONFIG_MTIME_NS = CONFIG_PATH.stat().st_mtime_ns
    return True


def parse_arguments() -> dict:
    """
    Parses the arguments
    :returns: Dictionary with arguments
    """
    parser = argparse.ArgumentParser()
    parser.add_argument("--phone", "-p", action="append")
    parser.add_argument(
        "--qr-login",
        dest="qr_login",
        action="store_true",
        help=(
            "Use QR code login instead of phone number (will only work if scanned from"
            " another device)"
        ),
    )
    parser.add_argument(
        "--data-root",
        dest="data_root",
        default="",
        help="Root path to store session files in",
    )
    parser.add_argument(
        "--no-auth",
        dest="no_auth",
        action="store_true",
        help="Disable authentication and API token input, exitting if needed",
    )
    parser.add_argument(
        "--proxy-host",
        dest="proxy_host",
        action="store",
        help="Proxy host, without port",
    )
    parser.add_argument(
        "--proxy-port",
        dest="proxy_port",
        action="store",
        type=int,
        help="Proxy port",
    )
    parser.add_argument(
        "--type-proxy",
        dest="proxy_type",
        action="store",
        default="mtproxy",
        choices=("mtproxy", "socks5", "http"),
        help="Proxy type: mtproxy, socks5 or http",
    )
    parser.add_argument(
        "--proxy-secret",
        dest="proxy_secret",
        action="store",
        help="MTProto proxy secret; required for --type-proxy mtproxy",
    )
    parser.add_argument(
        "--root",
        dest="disable_root_check",
        action="store_true",
        help="Disable `force_insecure` warning",
    )
    parser.add_argument(
        "--sandbox",
        dest="sandbox",
        action="store_true",
        help="Die instead of restart",
    )
    parser.add_argument(
        "--no-tty",
        dest="tty",
        action="store_false",
        default=True,
        help="Do not print colorful output using ANSI escapes",
    )
    parser.add_argument(
        "--no-git",
        dest="no_git",
        action="store_true",
        help="Disable git checks and updates",
    )
    parser.add_argument(
        "--no-web",
        action="store_true",
        help=argparse.SUPPRESS,
    )
    parser.add_argument(
        "--wipe",
        "-w",
        dest="wipe",
        action="store_true",
        help="Remove saved sessions and config, then exit",
    )
    arguments = parser.parse_args()
    logging.debug(arguments)
    return arguments


class SuperList(list):
    """
    Makes able: await self.allclients.send_message("foo", "bar")
    """

    def __getattribute__(self, attr: str) -> typing.Any:
        if hasattr(list, attr):
            return list.__getattribute__(self, attr)

        for obj in self:
            attribute = getattr(obj, attr)
            if callable(attribute):
                if inspect.iscoroutinefunction(attribute):

                    async def foobar(*args, **kwargs):
                        return [await getattr(_, attr)(*args, **kwargs) for _ in self]

                    return foobar
                return lambda *args, **kwargs: [
                    getattr(_, attr)(*args, **kwargs) for _ in self
                ]

            return [getattr(x, attr) for x in self]


class InteractiveAuthRequired(Exception):
    """Is being rased by Telethon, if phone is required"""


def raise_auth():
    """Raises `InteractiveAuthRequired`"""
    raise InteractiveAuthRequired()


def _code_name(code) -> str:
    return getattr(code, "co_qualname", code.co_name)


# Frames under these paths are task-creation machinery sitting between the
# task factory and the code that actually created the task: asyncio
# internals (create_task, ensure_future, gather) plus ratko's own tracking
# wrapper installed on the loop by _internal.install_task_tracking
_ASYNCIO_PREFIX = os.path.dirname(asyncio.__file__) + os.sep
_INTERNAL_WRAPPER_PATH = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "_internal.py"
)


def _await_chain(coro, limit: int = 8) -> str:
    chain = []
    current = coro
    seen = set()

    while current is not None and len(chain) < limit:
        marker = id(current)
        if marker in seen:
            break
        seen.add(marker)

        code = getattr(current, "cr_code", None) or getattr(current, "gi_code", None)
        if code is not None:
            chain.append(
                f"{_code_name(code)} ({code.co_filename}:{code.co_firstlineno})"
            )
            awaited = getattr(current, "cr_await", None)
            if awaited is None:
                awaited = getattr(current, "gi_yieldfrom", None)
            current = awaited
            continue

        if isinstance(current, asyncio.Future):
            chain.append(f"{type(current).__name__}(done={current.done()})")
            break

        chain.append(type(current).__qualname__)
        current = getattr(current, "cr_await", None)

    return " -> ".join(chain) or "<unknown>"


def _task_diagnostics(task) -> str:
    if task is None:
        return "task=<unavailable>"

    try:
        task_name = getattr(task, "_ratko_name", None) or task.get_name()
    except Exception:
        task_name = "<unnamed>"

    try:
        coro = task.get_coro()
    except Exception:
        coro = None

    code = getattr(coro, "cr_code", None) or getattr(coro, "gi_code", None)
    coro_name = _code_name(code) if code is not None else type(coro).__qualname__
    state = (
        "cancelled"
        if task.cancelled()
        else "done"
        if task.done()
        else "pending"
    )
    details = [
        f"task={task_name!r}",
        f"state={state}",
        f"coro={coro_name}",
        f"await={_await_chain(coro)}",
    ]

    try:
        stack = task.get_stack(limit=8)
    except Exception:
        stack = []

    if stack:
        details.append(
            "stack="
            + " | ".join(
                f"{frame.f_code.co_filename}:{frame.f_lineno}"
                f" in {frame.f_code.co_name}"
                for frame in stack
            )
        )

    created_at = getattr(task, "_ratko_created_at", None)
    if created_at:
        details.append("created_at=" + " | ".join(created_at))

    return "; ".join(details)


def _event_loop_exception_handler(loop, context):
    message = context.get("message", "Unhandled asyncio exception")
    task = context.get("task") or context.get("future")
    details = _task_diagnostics(task)

    source_traceback = context.get("source_traceback")
    if source_traceback is not None:
        try:
            source_lines = "".join(source_traceback.format()).strip().splitlines()
            if source_lines:
                details += "\nasyncio_created_at=" + " | ".join(source_lines[-6:])
        except Exception:
            pass

    if not task and context.get("handle") is not None:
        details += f"\nhandle={context['handle']!r}"

    if not task:
        extra = {
            key: repr(value)[:512]
            for key, value in context.items()
            if key not in {"message", "exception", "task", "future", "handle"}
        }
        if extra:
            details += f"\ncontext={extra!r}"

    exception = context.get("exception")
    if exception is not None:
        logging.getLogger().error(
            "Exception on event loop! %s\n%s",
            message,
            details,
            exc_info=(type(exception), exception, exception.__traceback__),
        )
        return

    logging.getLogger().error("Exception on event loop! %s\n%s", message, details)


def _task_factory(loop, coro, **kwargs):
    task = asyncio.Task(coro, loop=loop, **kwargs)

    try:
        code = getattr(coro, "cr_code", None) or getattr(coro, "gi_code", None)
        task_name = task.get_name()
        if code and (not task_name or str(task_name).startswith("Task-")):
            task._ratko_name = f"ratko:{_code_name(code)}"
            task.set_name(task._ratko_name)

        # Single caller frame instead of traceback.extract_stack, which
        # walked the whole stack (with FrameSummary construction) for
        # every created task while feeding only the exception log.
        # ensure_future/gather and the tracking wrapper add their own
        # frames between the factory and the real creator, so walk past
        # them
        origin = sys._getframe(2)
        walked = origin
        while walked is not None and (
            walked.f_code.co_filename.startswith(_ASYNCIO_PREFIX)
            or walked.f_code.co_filename == _INTERNAL_WRAPPER_PATH
        ):
            walked = walked.f_back
        if walked is not None:
            origin = walked
        task._ratko_created_at = [
            f"{origin.f_code.co_filename}:{origin.f_lineno}"
            f" in {origin.f_code.co_name}"
        ]
    except Exception:
        pass

    return task


class Heroku:
    """Main userbot instance, which can handle multiple clients"""

    def __init__(self):
        global BASE_DIR, BASE_PATH, CONFIG_PATH, SESSIONS_DIR
        self.omit_log = False
        self.arguments = parse_arguments()
        if self.arguments.no_git:
            os.environ["HEROKU_NO_GIT"] = "1"
            os.environ["RATKO_NO_GIT"] = "1"
        if self.arguments.data_root:
            BASE_PATH = Path(self.arguments.data_root).expanduser().resolve()
            BASE_PATH.mkdir(parents=True, exist_ok=True)
            BASE_DIR = str(BASE_PATH)
            CONFIG_PATH = BASE_PATH / "config.json"
            SESSIONS_DIR = os.path.join(BASE_DIR, "sessions")
            os.environ["HEROKU_DATA_ROOT"] = BASE_DIR
            os.environ["RATKO_DATA_ROOT"] = BASE_DIR
        try:
            self.loop = asyncio.get_running_loop()

        except RuntimeError:
            self.loop = asyncio.new_event_loop()
            asyncio.set_event_loop(self.loop)

        self.loop.set_task_factory(_task_factory)
        self.loop.set_exception_handler(_event_loop_exception_handler)

        install_task_tracking()

        self.clients = SuperList()
        self.ready = asyncio.Event()
        self._session_init_blocked = False
        self._shutdown_started = False
        self._migrate_sessions()
        self._read_sessions()
        self._get_api_token()
        self._get_proxy()
        self.startup_live = StartupLiveDisplay(enabled=self.arguments.tty)
        self._startup_live_claimed = False

    def _get_proxy(self):
        """
        Get proxy settings from --type-proxy, --proxy-host, --proxy-port
        and --proxy-secret
        and connection to use (depends on proxy - provided or not)
        """
        host = self.arguments.proxy_host
        port = self.arguments.proxy_port
        secret = self.arguments.proxy_secret
        proxy_type = (self.arguments.proxy_type or "mtproxy").lower()

        if not host and not port and not secret:
            self.proxy, self.conn = None, ConnectionTcpFull
            return

        if not host or not port:
            raise ValueError("--proxy-host and --proxy-port must be passed together")

        if proxy_type == "mtproxy":
            if not secret:
                raise ValueError("--proxy-secret is required for --type-proxy mtproxy")

            logging.debug("Using MTProxy: %s:%s", host, port)
            self.proxy = (host, port, secret)
            self.conn = ConnectionTcpMTProxyRandomizedIntermediate
            return

        if secret:
            raise ValueError(
                "--proxy-secret can only be used with --type-proxy mtproxy"
            )

        logging.debug("Using %s proxy: %s:%s", proxy_type, host, port)
        self.proxy = {
            "proxy_type": proxy_type,
            "addr": host,
            "port": port,
        }
        self.conn = ConnectionTcpFull

    def _migrate_sessions(self):
        os.makedirs(SESSIONS_DIR, mode=0o700, exist_ok=True)
        os.chmod(SESSIONS_DIR, 0o700)

        with os.scandir(BASE_DIR) as entries:
            legacy = [
                entry
                for entry in entries
                if entry.is_file()
                and entry.name.startswith(("heroku-", "ratko-"))
                and ".session" in entry.name
            ]

        for entry in legacy:
            target = os.path.join(SESSIONS_DIR, entry.name)
            if os.path.exists(target):
                continue

            try:
                shutil.move(entry.path, target)
            except OSError:
                logging.exception(
                    "Failed to migrate legacy session file %s", entry.path
                )

    def _read_sessions(self):
        """Gets sessions from environment and data directory"""
        sessions = {}
        with os.scandir(SESSIONS_DIR) as entries:
            for entry in entries:
                if (
                    not entry.is_file()
                    or not entry.name.startswith(("heroku-", "ratko-"))
                    or not entry.name.endswith(".session")
                    or "-bot-" in entry.name
                ):
                    continue

                session_name = entry.name.rsplit(".session", maxsplit=1)[0]
                telegram_id = session_name.split("-", maxsplit=1)[-1]
                if not telegram_id.isdigit():
                    continue

                # Keep Ratko sessions when both legacy names exist for one account.
                if telegram_id in sessions and not session_name.startswith("ratko-"):
                    continue

                sessions[telegram_id] = SQLiteSession(entry.path.rsplit(".session", 1)[0])

        self.sessions = list(sessions.values())

    def _get_api_token(self):
        """Get API Token from disk or environment"""
        api_token_type = collections.namedtuple("api_token", ("ID", "HASH"))

        api_id = get_config_key("api_id")
        api_hash = get_config_key("api_hash")
        legacy_path = Path(BASE_DIR) / "api_token.txt"
        if (not api_id or not api_hash) and legacy_path.is_file():
            try:
                api_id, api_hash = (
                    line.strip() for line in legacy_path.read_text().splitlines()
                )
                save_config_key("api_id", int(api_id))
                save_config_key("api_hash", api_hash)
                self._get_api_token()
                legacy_path.unlink()
                logging.debug("Migrated api_token.txt to config.json")
                return
            except (TypeError, ValueError):
                logging.warning("Legacy api_token.txt is invalid")

        if not api_id or not api_hash:
            try:
                from . import api_token as bundled_api_token

                api_id = bundled_api_token.ID
                api_hash = bundled_api_token.HASH
            except (AttributeError, ImportError):
                api_id = os.environ.get("api_id")
                api_hash = os.environ.get("api_hash")

        try:
            api_id = int(api_id)
        except (TypeError, ValueError):
            api_id = 0

        self.api_token = (
            api_token_type(api_id, api_hash)
            if api_id > 0 and isinstance(api_hash, str) and len(api_hash) == 32
            else None
        )

    async def _get_token(self):
        """Reads or waits for user to enter API credentials"""
        while self.api_token is None:
            if self.arguments.no_auth:
                return
            run_config()
            importlib.invalidate_caches()
            self._get_api_token()

    async def save_client_session(
        self,
        client: CustomTelegramClient,
        *,
        delay_restart: bool = False,
        require_inline_bot: bool = False,
        allow_random_bot: bool = False,
    ):
        if hasattr(client, "tg_id"):
            telegram_id = client.tg_id
        else:
            if not (me := await client.get_me()):
                raise RuntimeError("Attempted to save non-inited session")

            telegram_id = me.id
            client._tg_id = telegram_id
            client.tg_id = telegram_id
            client.id = telegram_id
            client.hikka_me = me
            client.heroku_me = me
            register_secret(StringSession.save(client.session))
            register_secret(getattr(me, "phone", None))

        session = SQLiteSession(
            os.path.join(
                SESSIONS_DIR,
                f"ratko-{telegram_id}",
            )
        )

        session.set_dc(
            client.session.dc_id,
            client.session.server_address,
            client.session.port,
        )

        session.auth_key = client.session.auth_key
        client.heroku_db = database.Database(client)
        await client.heroku_db.init()

        try:
            db = client.heroku_db
            existing = db.get("heroku.inline", "custom_bot", False)
        except Exception:
            existing = False

        if not existing and require_inline_bot:
            await self._prompt_custom_inline_bot(client, db)
        elif not existing and allow_random_bot:
            db.set("heroku.inline", "custom_bot", generate_inline_bot_username())
            await db.remote_force_save()

        session.save()

        for suffix in ("", "-journal", "-wal", "-shm"):
            try:
                (
                    Path(SESSIONS_DIR) / f"heroku-{telegram_id}.session{suffix}"
                ).unlink(missing_ok=True)
            except OSError:
                logging.warning(
                    "Unable to remove legacy session sidecar for account %s",
                    telegram_id,
                )

        client.session = session

        if not delay_restart:
            await client.disconnect()
            restart()

        if delay_restart:
            await client.disconnect()
            await asyncio.sleep(3600)

    async def _phone_login(self, client: CustomTelegramClient) -> bool:
        phone = input(
            "\033[0;96mEnter phone: \033[0m" if self.arguments.tty else "Enter phone: "
        )

        await client.start(phone)

        me = await client.get_me()
        telegram_id = me.id
        client._tg_id = telegram_id
        client.tg_id = telegram_id
        client.id = telegram_id
        client.hikka_me = me
        client.heroku_me = me
        register_secret(StringSession.save(client.session))
        register_secret(getattr(me, "phone", None))

        db = database.Database(client)
        await db.init()
        await self._prompt_custom_inline_bot(client, db)

        await self.save_client_session(client)
        self.clients += [client]
        return True

    async def _prompt_custom_inline_bot(
        self,
        client: CustomTelegramClient,
        db: database.Database,
    ) -> str:
        while True:
            bot = normalize_inline_bot_username(
                input(
                    "You must enter a custom inline bot username "
                    "(e.g. my_cool_bot): "
                )
            )
            if not bot:
                print(
                    "Invalid username: use 5-32 ASCII letters, digits and "
                    "underscore, start with a letter, and end with 'bot'."
                )
                continue

            try:
                if not await self._check_bot(client, bot):
                    print("Bot username is occupied. Try again.")
                    continue
            except Exception:
                print("Something went wrong")
                continue

            db.set("heroku.inline", "custom_bot", bot)
            await db.remote_force_save()
            print("Bot username saved!")
            return bot

    async def _check_bot(
        self,
        client: CustomTelegramClient,
        username: str,
    ) -> bool:
        username = username.strip("@")
        async with client.conversation("@BotFather", exclusive=False) as conv:
            try:
                m = await conv.send_message("/token")
            except YouBlockedUserError:
                await client(UnblockRequest(id="@BotFather"))
                m = await conv.send_message("/token")
            r = await conv.get_response()

            await m.delete()
            await r.delete()

            if hasattr(r, "reply_markup") and hasattr(r.reply_markup, "rows"):
                for row in r.reply_markup.rows:
                    for button in row.buttons:
                        if username != button.text.strip("@"):
                            continue

                        m = await conv.send_message("/cancel")
                        r = await conv.get_response()

                        await m.delete()
                        await r.delete()

                        return True

        try:
            await client.get_entity(f"{username}")
        except ValueError:
            return True

    async def _initial_setup(self) -> bool:
        """Responsible for first start"""
        if self.arguments.no_auth:
            return False

        if not sys.stdin.isatty():
            logging.critical(
                "Interactive login is required, but no terminal is attached. "
                "The session was likely terminated and must be re-authorized. "
                "Refusing to prompt in a non-interactive environment to avoid "
                "a restart loop. Re-login manually or run me from a terminal."
            )
            raise RuntimeError("No TTY available for interactive login")

        client = CustomTelegramClient(
            MemorySession(),
            self.api_token.ID,
            self.api_token.HASH,
            connection=self.conn,
            proxy=self.proxy,
            connection_retries=None,
            device_model=get_app_name(),
            system_version=generate_random_system_version(),
            app_version=".".join(map(str, __version__)) + " x64",
            lang_code="en",
            system_lang_code="en-US",
        )
        await client.connect()

        print(
            ("\033[0;96m{}\033[0m" if self.arguments.tty else "{}").format(
                "You can use QR-code to login from another device (your friend's"
                " phone, for example)."
            )
        )

        user_choice = input(
            "\033[0;96mUse QR code? [y/N]: \033[0m"
            if self.arguments.tty
            else "Use QR code? [y/N]: "
        ).lower()

        match user_choice:
            case "y":
                pass
            case _:
                return await self._phone_login(client)

        print("\033[0;96mLoading QR code...\033[0m")
        qr_login = await client.qr_login()

        def print_qr():
            qr = QRCode()
            qr.add_data(qr_login.url)
            print("\033[2J\033[3;1f")
            qr.print_ascii(invert=True)
            print("\033[0;96mScan the QR code above to log in.\033[0m")
            print("\033[0;96mPress Ctrl+C to cancel.\033[0m")

        async def qr_login_poll() -> bool:
            logged_in = False
            while not logged_in:
                try:
                    logged_in = await qr_login.wait(10)
                except asyncio.TimeoutError:
                    try:
                        await qr_login.recreate()
                        print_qr()
                    except SessionPasswordNeededError:
                        return True
                except SessionPasswordNeededError:
                    return True
                except KeyboardInterrupt:
                    print("\033[2J\033[3;1f")
                    return None

            return False

        match await qr_login_poll():
            case None:
                return await self._phone_login(client)

            case True:
                print_banner("2fa.txt")
                password = await client(GetPasswordRequest())
                while True:
                    _2fa = getpass(
                        f"\033[0;96mEnter 2FA password ({password.hint}): \033[0m"
                        if self.arguments.tty
                        else f"Enter 2FA password ({password.hint}): "
                    )
                    try:
                        await client._on_login(
                            (
                                await client(
                                    CheckPasswordRequest(
                                        compute_check(password, _2fa.strip())
                                    )
                                )
                            ).user
                        )
                    except PasswordHashInvalidError:
                        print("\033[0;91mInvalid 2FA password!\033[0m")
                    except FloodWaitError as e:
                        seconds, minutes, hours = (
                            e.seconds % 3600 % 60,
                            e.seconds % 3600 // 60,
                            e.seconds // 3600,
                        )
                        seconds, minutes, hours = (
                            f"{seconds} second(-s)",
                            f"{minutes} minute(-s) " if minutes else "",
                            f"{hours} hour(-s) " if hours else "",
                        )
                        print(
                            "\033[0;91mYou got FloodWait error! Please wait"
                            f" {hours}{minutes}{seconds}\033[0m"
                        )
                        return False
                    else:
                        break
            case False:
                pass

        print_banner("success.txt")
        print("\033[0;92mLogged in successfully!\033[0m")
        await self.save_client_session(client, require_inline_bot=True)
        self.clients += [client]

        return True

    async def _init_clients(self) -> bool:
        """
        Reads session from disk and inits them
        :returns: `True` if at least one client started successfully
        """
        self._session_init_blocked = False
        api_token = self.api_token
        if api_token is None:
            return False

        for session in self.sessions.copy():
            client = None
            keep_client = False
            reload_sessions = False
            delete_session = False
            try:
                client = CustomTelegramClient(
                    session,
                    api_token.ID,
                    api_token.HASH,
                    connection=self.conn,
                    proxy=self.proxy,
                    connection_retries=None,
                    device_model=get_app_name(),
                    system_version=generate_random_system_version(),
                    app_version=".".join(map(str, __version__)) + " x64",
                    lang_code="en",
                    system_lang_code="en-US",
                )
                if session.server_address == "0.0.0.0":
                    patcher.patch(client, session)

                await client.connect()
                client.phone = "None"

                if not await client.is_user_authorized():
                    raise InteractiveAuthRequired

                self.clients += [client]
                keep_client = True
            except sqlite3.OperationalError:
                self._session_init_blocked = True
                logging.error(
                    "Check that this is the only instance running. "
                    "If that doesn't help, delete the file '%s'",
                    session.filename,
                )
                continue
            except AuthKeyDuplicatedError:
                for suffix in ("", "-journal", "-wal", "-shm"):
                    Path(f"{session.filename}{suffix}").unlink(missing_ok=True)
                self.sessions.remove(session)
            except TypeError:
                logging.exception("Failed to initialize session %s", session.filename)
                self._session_init_blocked = True
            except ApiIdInvalidError:
                # Bad API hash/ID
                run_config()
                self._get_api_token()
                reload_sessions = True
                return False
            except ValueError:
                logging.exception("Invalid session or connection configuration")
                self._session_init_blocked = True
            except PhoneNumberInvalidError:
                logging.error(
                    "Phone number is incorrect. Use international format (+XX...) "
                    "and don't put spaces in it."
                )
                self.sessions.remove(session)
                delete_session = True
            except (AuthKeyUnregisteredError, InteractiveAuthRequired):
                logging.error(
                    "Session %s was terminated and re-auth is required",
                    session.filename,
                )
                self.sessions.remove(session)
                delete_session = True
            finally:
                if client is not None and not keep_client:
                    with contextlib.suppress(Exception):
                        await client.disconnect()
                if delete_session:
                    for suffix in ("", "-journal", "-wal", "-shm"):
                        with contextlib.suppress(OSError):
                            Path(f"{session.filename}{suffix}").unlink(missing_ok=True)
                if reload_sessions:
                    for loaded_session in self.sessions:
                        with contextlib.suppress(Exception):
                            loaded_session.close()
                    self._read_sessions()

        return bool(self.clients)

    async def amain_wrapper(self, client: CustomTelegramClient):
        """Wrapper around amain"""
        try:
            first = True
            is_connected = getattr(client, "is_connected", None)
            already_connected = callable(is_connected) and bool(is_connected())
            me = None
            if already_connected and getattr(client, "_authorized", None) is not False:
                me = await client.get_me()
            if me is None:
                await client.start()
                me = await client.get_me()
            if me is None:
                raise RuntimeError("Failed to fetch authorized Telegram user")
            client._tg_id = me.id
            client.tg_id = me.id
            client.id = me.id
            client.hikka_me = me
            client.heroku_me = me
            register_secret(StringSession.save(client.session))
            register_secret(getattr(me, "phone", None))

            while await self.amain(first, client):
                first = False
        finally:
            await client.disconnect()

    async def _badge(self, client: CustomTelegramClient):
        """Call the badge in shell"""
        try:
            if version.NO_GIT:
                build = "unknown"
                upd = "Git disabled"
            else:

                def _read_git_state() -> tuple[str, str]:
                    import git

                    with git.Repo() as repo:
                        head_sha = repo.head.commit.hexsha
                        diff = repo.git.log(
                            [f"HEAD..origin/{version.DEFAULT_BRANCH}", "--oneline"]
                        )
                    return head_sha, "Update required" if diff else "Up-to-date"

                build, upd = await utils.run_sync(_read_git_state)
            pref = client.heroku_db.get("heroku.main", "command_prefix", None)

            if not self.omit_log:
                logging.debug(
                    "\nRatko %s #%s (%s) started",
                    ".".join(list(map(str, list(__version__)))),
                    build[:7],
                    upd,
                )
                self.omit_log = True

            try:
                log_chat_id = (
                    logging.getLogger().handlers[0].get_logid_by_client(client.tg_id)
                )
                message_thread_id = (
                    await logging.getLogger()
                    .handlers[0]
                    .get_logs_topic_id_by_client(client.tg_id)
                )

                await client.heroku_inline.bot.send_photo(
                    log_chat_id,
                    f"{version.REPO_URL}/raw/{version.DEFAULT_BRANCH}/banner.jpg",
                    caption=(
                        "{} <b>{} started!</b>\n\n<tg-emoji emoji-id=5231065262228250587>⚙</tg-emoji> <b>GitHub commit SHA: <a"
                        f' href="{version.REPO_URL}/commit/{{}}">{{}}</a></b>\n<tg-emoji emoji-id=5873225338984599714>🔎</tg-emoji>'
                        " <b>Update status: {}</b>\n<tg-emoji emoji-id=5870903672937911120>🕶</tg-emoji> <b>Prefix:</b> <code>{}</code>"
                    ).format(
                        (
                            utils.get_platform_emoji()
                            if client.heroku_me.premium is True
                            else "Ratko"
                        ),
                        ".".join(list(map(str, list(__version__)))),
                        build,
                        build[:7],
                        upd,
                        "." if pref is None else pref,
                    ),
                    message_thread_id=message_thread_id,
                )
            except Exception as badge_error:
                logging.debug(f"Failed to send badge photo: {badge_error}")
            logging.debug(
                "· Started for %s · Prefix: «%s» ·",
                client.tg_id,
                client.heroku_db.get(__name__, "command_prefix", False) or ".",
            )
        except Exception:
            logging.exception("Badge error")

    async def _notify_writes_blocked(
        self,
        client: CustomTelegramClient,
        db: database.Database,
        translator: Translator | None,
    ) -> None:
        if not getattr(db, "_writes_blocked", False):
            return

        try:
            prefix = None
            db_get = getattr(db, "get", None)
            if callable(db_get):
                with contextlib.suppress(Exception):
                    prefix = db_get(__name__, "command_prefix", None)
            if not isinstance(prefix, str) or not prefix:
                prefix = "."

            raw_reason = (
                getattr(db, "_write_block_reason", None) or "database load failed"
            )
            reason = utils.escape_html(str(raw_reason))

            getkey = (
                getattr(translator, "getkey", None)
                if translator is not None
                else None
            )

            backup_line = ""
            backup_path = getattr(db, "_corrupt_backup_path", None)
            if backup_path is not None:
                backup_name = (
                    backup_path.name
                    if isinstance(backup_path, Path)
                    else Path(str(backup_path)).name
                )
                if backup_name:
                    backup_tpl = (
                        getkey("main.db_writes_blocked_backup")
                        if callable(getkey)
                        else False
                    )
                    if not isinstance(backup_tpl, str) or not backup_tpl:
                        backup_tpl = "\nCorrupt copy saved as <code>{backup}</code>."
                    backup_line = backup_tpl.format(
                        backup=utils.escape_html(backup_name)
                    )

            tpl = getkey("main.db_writes_blocked") if callable(getkey) else False
            if not isinstance(tpl, str) or not tpl:
                tpl = (
                    "⚠️ <b>Database failed to load</b> (<code>{reason}</code>).\n\n"
                    "Writes are currently <b>blocked</b> (fail-closed) to protect "
                    "your existing data.{backup_line}\n\n"
                    "Recover your database with <code>{prefix}restoredb</code> or "
                    "<code>{prefix}restoreall</code>."
                )

            text = tpl.format(
                reason=reason,
                backup_line=backup_line,
                prefix=utils.escape_html(prefix),
            )
            await client.send_message("me", text, parse_mode="HTML")
        except Exception as exc:
            logging.warning(
                "Failed to send writes-blocked notification to Saved Messages: %s",
                exc,
            )

    async def _add_dispatcher(
        self,
        client: CustomTelegramClient,
        modules: loader.Modules,
        db: database.Database,
    ):
        """Inits and adds dispatcher instance to client"""
        dispatcher = CommandDispatcher(modules, client, db)
        client.dispatcher = dispatcher
        modules.check_security = dispatcher.check_security

        client.add_event_handler(
            dispatcher.handle_incoming,
            events.NewMessage,
        )

        client.add_event_handler(
            dispatcher.handle_incoming,
            events.ChatAction,
        )

        client.add_event_handler(
            dispatcher.handle_command,
            events.NewMessage(forwards=False),
        )

        client.add_event_handler(
            dispatcher.handle_command,
            events.MessageEdited(),
        )

        client.add_event_handler(
            dispatcher.handle_raw,
            events.Raw(),
        )

    async def amain(self, first: bool, client: CustomTelegramClient):
        """Entrypoint for async init, run once for each user"""
        progress = None
        if not self._startup_live_claimed:
            self._startup_live_claimed = True
            progress = self.startup_live

        client.parse_mode = "HTML"
        is_connected = getattr(client, "is_connected", None)
        already_ready = (
            callable(is_connected)
            and bool(is_connected())
            and getattr(client, "_authorized", None) is not False
            and (
                getattr(client, "heroku_me", None) is not None
                or getattr(client, "_authorized", None) is True
            )
        )
        if not already_ready:
            await client.start()
        if progress is not None:
            progress.stage("session connected", advance=True, stage="Session")

        db = database.Database(client)
        client.heroku_db = db
        await db.init()
        if progress is not None:
            progress.stage("database initialized", advance=True, stage="Database")
        logging.debug("Got DB")
        logging.debug("Loading logging config...")

        translator = Translator(client, db)

        await translator.init()
        if progress is not None:
            progress.stage("translations loaded", advance=True, stage="Translator")
        modules = loader.Modules(client, db, self.clients, translator)
        modules.startup_progress = progress
        client.loader = modules

        await self._add_dispatcher(client, modules, db)
        if progress is not None:
            progress.stage("dispatcher ready", advance=True, stage="Dispatcher")

        # Stage 1: overlap inline bot startup with core module loading;
        # external modules load asynchronously in Stage 2 (LoaderMod._update_modules).
        inline_task = asyncio.create_task(modules.inline.register_manager())
        inline_awaited = False
        stage1_failed = False
        try:
            await modules.register_all(None, no_external=True)
            modules.send_config()
            if progress is not None:
                progress.stage("configuration sent", advance=True, stage="Config")
            inline_awaited = True
            await inline_task
        except BaseException:
            stage1_failed = True
            raise
        finally:
            if not inline_task.done():
                inline_task.cancel()
            if not inline_awaited or not inline_task.done():
                with contextlib.suppress(BaseException):
                    await inline_task
            if stage1_failed:
                stop_inline = getattr(modules.inline, "_stop", None)
                if callable(stop_inline):
                    with contextlib.suppress(Exception):
                        stop_res = stop_inline()
                        if inspect.isawaitable(stop_res):
                            await stop_res
        if progress is not None:
            progress.stage("inline manager ready", advance=True, stage="Inline")
        await db.ensure_content_channel()
        if progress is not None:
            progress.stage("content channel linked", advance=True, stage="Assets")
        await modules.send_ready()
        if progress is not None:
            progress.stage("modules initialized", advance=True, stage="Ready")

        if progress is not None:
            progress.finalize()
            modules.startup_progress = None
            print("все ратко запустилось")

        badge_task = None
        notify_blocked_task = None
        try:
            if first:
                badge_task = asyncio.ensure_future(self._badge(client))

                def _consume_badge(task: asyncio.Future) -> None:
                    if not task.cancelled():
                        exc = task.exception()
                        if exc is not None:
                            logging.debug("Background badge task failed: %s", exc)

                badge_task.add_done_callback(_consume_badge)

            if getattr(db, "_writes_blocked", False):
                notify_blocked_task = asyncio.ensure_future(
                    self._notify_writes_blocked(client, db, translator)
                )

                def _consume_notify(task: asyncio.Future) -> None:
                    if not task.cancelled():
                        exc = task.exception()
                        if exc is not None:
                            logging.warning(
                                "Background writes-blocked notification failed: %s",
                                exc,
                            )

                notify_blocked_task.add_done_callback(_consume_notify)

            await client.run_until_disconnected()
        finally:
            for bg_task in (badge_task, notify_blocked_task):
                if bg_task is not None and not bg_task.done():
                    bg_task.cancel()
                    with contextlib.suppress(BaseException):
                        await bg_task

    async def _main(self):
        """Main entrypoint"""
        initialized = bool(self.clients)
        while not initialized:
            await self._get_token()
            if self.api_token is None:
                return

            initialized = bool(self.sessions) and await self._init_clients()
            if initialized:
                break
            if self._session_init_blocked:
                logging.critical(
                    "Saved sessions could not be opened; refusing to overwrite them"
                )
                return
            if self.sessions:
                continue
            initialized = await self._initial_setup()
            if not initialized:
                return

        self.loop.set_exception_handler(_event_loop_exception_handler)

        if self.arguments.tty:
            sys.stdout.write(
                build_startup_logo(
                    "startup",
                    ".".join(map(str, __version__)),
                    "loading",
                )
            )
            sys.stdout.write(
                "логи сохраняються в ratko.log в корне ратко юзербот\n\n"
            )
            sys.stdout.flush()

        self.startup_live.start()
        self.startup_live.stage("Starting userbot", stage="Boot")
        await asyncio.gather(*[self.amain_wrapper(client) for client in self.clients])

    async def _shutdown_handler(self):
        if self._shutdown_started:
            return

        self._shutdown_started = True
        run_exit_flushers()
        self.startup_live.stop()
        for client in self.clients:
            inline = getattr(getattr(client, "loader", None), "inline", None)
            if inline:
                try:
                    await inline._stop()
                except Exception:
                    logging.exception("Failed to stop inline manager")
        for c in self.clients:
            with contextlib.suppress(Exception):
                await c.disconnect()

        current = asyncio.current_task()
        tasks = [task for task in asyncio.all_tasks() if task is not current]
        for task in tasks:
            task.cancel()

        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)

    def main(self):
        """Main entrypoint"""
        if sys.platform != "win32":
            try:
                self.loop.add_signal_handler(
                    signal.SIGINT, lambda: asyncio.create_task(self._shutdown_handler())
                )
                self.loop.add_signal_handler(
                    signal.SIGTERM, lambda: asyncio.create_task(self._shutdown_handler())
                )
            except NotImplementedError:
                logging.warning("Signal handlers not supported on this platform.")
        else:
            logging.info("Running on Windows — skipping signal handler.")

        try:
            self.loop.run_until_complete(self._main())
        except KeyboardInterrupt:
            logging.info("KeyboardInterrupt received.")
            self.loop.run_until_complete(self._shutdown_handler())
        except asyncio.CancelledError:
            logging.info("Main loop cancelled.")
        except Exception as e:
            logging.exception("Unexpected exception in main loop: %s", e)
        finally:
            logging.info("Bye!")
            try:
                self.loop.run_until_complete(self._shutdown_handler())
            except Exception:
                pass


ratko = Heroku()
heroku = ratko
