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
import atexit
import base64
import contextlib
import html
import logging
import os
import random
import re
import signal
import sys
from collections.abc import Callable
from logging.handlers import RotatingFileHandler
from urllib.parse import quote, unquote, urljoin, urlsplit


_exit_flushers: list[Callable] = []


def register_exit_flusher(flusher: Callable) -> None:
    """Register a sync callback, which is run before process replacement"""
    if flusher not in _exit_flushers:
        _exit_flushers.append(flusher)


def run_exit_flushers() -> None:
    """Flush pending state before the process is replaced or terminated"""
    for flusher in _exit_flushers.copy():
        with contextlib.suppress(Exception):
            flusher()


_secrets = set()
_secrets_sorted: list[str] = []
_SECRET_NAMES_PATTERN = (
    r"(?:token|password|passwd|secret|api_?hash|api_?key|auth_?key|"
    r"string_?session|session_?string|private_?key|basic_auth|redis_uri|"
    r"redis_url|database_url|db_uri|credentials)"
)
_secret_names = re.compile(_SECRET_NAMES_PATTERN, re.I | re.ASCII)
# Lowercase ASCII byte needles that losslessly cover every branch of
# _SECRET_NAMES_PATTERN. Using C-level bytes.__contains__ (fastsearch) on
# raw.lower() is ~25x faster than a case-insensitive regex alternation over
# multi-MB JSON blobs because CPython's re engine cannot use literal prefilters
# across multi-branch re.I alternations.
_SECRET_RAW_SUBSTRINGS = (
    b"api_key",
    b"token",
    b"passw",
    b"secret",
    b"api_hash",
    b"apikey",
    b"apihash",
    b"auth_key",
    b"authkey",
    b"basic_auth",
    b"session",
    b"private",
    b"_uri",
    b"_url",
    b"credentials",
)
# JSON \u00XX escapes that can decode to any ASCII character in [A-Za-z_-]
# (\u002d, \u0041-\u005a, \u005f, \u0061-\u007a); avoids false positives on
# control escapes (\u0000-\u001f) and non-ASCII escapes (\u04xx, etc.).
_JSON_ASCII_LETTER_ESCAPE_RE = re.compile(rb"\\u00[24567][0-9a-f]")


def key_name_is_secret(name: str) -> bool:
    """Return True if a key name matches known secret patterns."""
    return _secret_names.search(name) is not None


def raw_json_may_contain_secrets(raw: bytes) -> bool:
    """Lossless pre-filter on UTF-8 JSON bytes before deep secret scanning."""
    lowered = raw.lower()
    for needle in _SECRET_RAW_SUBSTRINGS:
        if needle in lowered:
            return True
    return (
        b"\\u00" in lowered
        and _JSON_ASCII_LETTER_ESCAPE_RE.search(lowered) is not None
    )

# Precompiled redaction patterns: compiling them once instead of on every
# redact() call (which runs for every log record) dominated the log pipeline
_PRIVATE_KEY_RE = re.compile(
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
    re.S,
)
_BOT_LIKE_TOKEN_RE = re.compile(r"(?<!\d)\d{5,16}:[A-Za-z0-9_-]{30,}")
_API_TOKEN_RE = re.compile(r"\b(?:sk-|ghp_|github_pat_)[A-Za-z0-9_-]{16,}")
_AUTH_HEADER_RE = re.compile(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9+/_.=-]+")
_URL_CREDENTIALS_RE = re.compile(r"(\w+://)[^\s/@]+:[^\s/@]+@")
_KEY_VALUE_SECRET_RE = re.compile(
    r"(?i)((?<![\w.-])[\"']?[\w.-]*(?:token|password|passwd|secret|api_?key|api_?hash|"
    r"auth_?key|string_?session|session_?string|private_?key|basic_auth|"
    r"redis_uri|redis_url|database_url|db_uri|credentials)[\"']?\s*[:=]\s*)"
    r"""(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s&,;<>]+)"""
)


def register_secret(value):
    """Register a value, which must never appear in logs"""
    if isinstance(value, dict):
        for item in value.values():
            register_secret(item)
    elif isinstance(value, (list, tuple, set)):
        for item in value:
            register_secret(item)
    elif (
        isinstance(value, str)
        and len(value) >= 4
        # Отсекаем мусор: пустые/пробельные/без единого буквоцифрового
        # символа (пустой пароль в конфиге модуля давал replace("",
        # "[REDACTED]") между каждой буквой каждой строки лога)
        and value.strip()
        and any(char.isalnum() for char in value)
        # Короткие чисто-буквенные значения не регистрируем: substring-
        # замена такого секрета калечит логи (пароль "ratko" затирал имя
        # логгера). Контекстные паттерны ниже всё равно ловят password: xxx
        and (len(value) >= 8 or not value.isalnum())
    ):
        _secrets.update((value, html.escape(value), quote(value, safe="")))
        if ":" in value:
            _secrets.add(base64.b64encode(value.encode()).decode())
        # redact() matches secrets longest-first; the sorted order is
        # maintained here so the hot path does not re-sort on every record
        global _secrets_sorted
        _secrets_sorted = sorted(_secrets, key=len, reverse=True)


def register_secrets(data):
    """Scan a dict/list iteratively and register values of secret-looking keys"""
    containers = (dict, list, tuple)
    if not isinstance(data, containers):
        return

    stack = [data]
    seen: set[int] = {id(data)}
    secret_stack = []
    search = _secret_names.search
    key_cache: dict[str, bool] = {}
    cache_get = key_cache.get
    scalar_key_types = (int, float, bool)

    while stack:
        current = stack.pop()
        if isinstance(current, dict):
            for key, value in current.items():
                if type(key) is str:
                    is_secret = cache_get(key)
                    if is_secret is None:
                        is_secret = search(key) is not None
                        key_cache[key] = is_secret
                elif key is None or type(key) in scalar_key_types:
                    is_secret = False
                else:
                    key_str = str(key)
                    is_secret = cache_get(key_str)
                    if is_secret is None:
                        is_secret = search(key_str) is not None
                        key_cache[key_str] = is_secret

                if is_secret:
                    secret_stack.append(value)
                elif isinstance(value, containers):
                    vid = id(value)
                    if vid not in seen:
                        seen.add(vid)
                        stack.append(value)
        else:
            for value in current:
                if isinstance(value, containers):
                    vid = id(value)
                    if vid not in seen:
                        seen.add(vid)
                        stack.append(value)

    if not secret_stack:
        return

    before = len(_secrets)
    secret_seen: set[int] = set()
    while secret_stack:
        value = secret_stack.pop()
        if isinstance(value, dict):
            vid = id(value)
            if vid not in secret_seen:
                secret_seen.add(vid)
                secret_stack.extend(value.values())
        elif isinstance(value, (list, tuple, set)):
            vid = id(value)
            if vid not in secret_seen:
                secret_seen.add(vid)
                secret_stack.extend(value)
        elif (
            isinstance(value, str)
            and len(value) >= 4
            and value.strip()
            and any(char.isalnum() for char in value)
            and (len(value) >= 8 or not value.isalnum())
        ):
            _secrets.update((value, html.escape(value), quote(value, safe="")))
            if ":" in value:
                _secrets.add(base64.b64encode(value.encode()).decode())

    if len(_secrets) != before:
        global _secrets_sorted
        _secrets_sorted = sorted(_secrets, key=len, reverse=True)


def register_secret_if_named(key, value):
    """Inspect nested module settings when saved via a config pointer."""
    if _secret_names.search(str(key)):
        register_secret(value)
    elif key == "__config__":
        register_secrets(value)


def redact(text, heuristics=True):
    """Replace all registered and pattern-matched secrets with [REDACTED]"""
    text = str(text)
    for secret in _secrets_sorted:
        text = text.replace(secret, "[REDACTED]")
    if not heuristics:
        return text
    text = _PRIVATE_KEY_RE.sub("[REDACTED PRIVATE KEY]", text)
    text = _BOT_LIKE_TOKEN_RE.sub("[REDACTED]", text)
    text = _API_TOKEN_RE.sub("[REDACTED]", text)
    text = _AUTH_HEADER_RE.sub(r"\1 [REDACTED]", text)
    text = _URL_CREDENTIALS_RE.sub(r"\1[REDACTED]@", text)
    text = _KEY_VALUE_SECRET_RE.sub(r"\1[REDACTED]", text)
    return text


class PrivateRotatingFileHandler(RotatingFileHandler):
    def _open(self):
        stream = super()._open()
        if hasattr(os, "fchmod"):
            os.fchmod(stream.fileno(), 0o600)
        else:
            os.chmod(self.baseFilename, 0o600)
        return stream


register_secrets(dict(os.environ))


_background_tasks: set[asyncio.Task] = set()


def _track_task(task: asyncio.Task) -> asyncio.Task:
    """Keep a strong reference to the task, so it is not garbage-collected mid-flight"""
    _background_tasks.add(task)
    task.add_done_callback(_background_tasks.discard)
    return task


def install_task_tracking():
    """Patch the event loop, so every created task is tracked via a strong reference"""
    loop_cls = asyncio.base_events.BaseEventLoop
    if getattr(loop_cls.create_task, "_heroku_tracked", False):
        return

    original_create_task = loop_cls.create_task

    def create_task(self, coro, **kwargs):
        return _track_task(original_create_task(self, coro, **kwargs))

    create_task._heroku_tracked = True
    loop_cls.create_task = create_task


def validate_url(url):
    """Check that the given URL is a valid HTTPS target for code downloads"""
    parsed = urlsplit(url)
    if (
        parsed.scheme != "https"
        or not parsed.hostname
        or parsed.username is not None
        or parsed.password is not None
        or any(ord(char) < 33 or char == "\\" for char in url)
    ):
        raise ValueError("Code downloads require an HTTPS URL without credentials")

    parsed.port  # accessing the port raises ValueError if it is malformed
    return parsed


def auth_for_url(url, auth, trusted_url):
    """Attach basic auth only if the target stays within the trusted root"""
    target = validate_url(url)
    if not auth or not trusted_url:
        return None

    trusted = validate_url(trusted_url)
    if (target.hostname, target.port or 443) != (
        trusted.hostname,
        trusted.port or 443,
    ):
        return None

    path = unquote(target.path)
    root = unquote(trusted.path).rstrip("/") + "/"
    if (
        ".." in path.split("/")
        or "%" in path
        or "\\" in path
        or not path.startswith(root)
    ):
        return None

    return tuple(auth.split(":", 1))


def fetch_text(url, *, auth=None, trusted_url=None, max_size=5 * 1024 * 1024):
    """
    Download remote code with HTTPS-only validation, manual redirect
    handling and a size limit
    """
    import requests

    with requests.Session() as session:
        session.trust_env = False
        for _ in range(6):
            validate_url(url)
            session.cookies.clear()
            with session.get(
                url,
                auth=auth_for_url(url, auth, trusted_url),
                allow_redirects=False,
                timeout=(10, 30),
                stream=True,
            ) as response:
                if response.is_redirect:
                    url = urljoin(url, response.headers["Location"])
                    continue

                response.raise_for_status()
                content = bytearray()
                for chunk in response.iter_content(65536):
                    content.extend(chunk)
                    if len(content) > max_size:
                        raise ValueError("Downloaded content exceeds the size limit")

                return content.decode("utf-8-sig")

    raise requests.TooManyRedirects("Too many redirects while downloading code")


async def fw_protect():
    await asyncio.sleep(random.randint(1000, 2000) / 1000)


def get_startup_callback() -> Callable:
    return lambda *_: os.execl(
        sys.executable,
        sys.executable,
        "-m",
        os.path.relpath(os.path.abspath(os.path.dirname(os.path.abspath(__file__)))),
        *sys.argv[1:],
    )


def die():
    """Platform-dependent way to kill the current process group"""
    run_exit_flushers()

    match True:
        case _ if "DOCKER" in os.environ:
            sys.exit(0)
        case _ if sys.platform == "win32":
            sys.exit(0)
        case _:
            os.killpg(os.getpgid(os.getpid()), signal.SIGTERM)


def restart():
    run_exit_flushers()

    if "--sandbox" in " ".join(sys.argv):
        exit(0)

    if "HEROKU_DO_NOT_RESTART2" in os.environ:
        print(
            "herokutl 2.0.5 or higher is required; reinstall requirements.txt."
        )
        sys.exit(0)

    logging.getLogger().setLevel(logging.CRITICAL)

    print("🔄 Restarting...")

    if "HEROKU_DO_NOT_RESTART" not in os.environ:
        os.environ["HEROKU_DO_NOT_RESTART"] = "1"
    else:
        os.environ["HEROKU_DO_NOT_RESTART2"] = "1"

    if "DOCKER" in os.environ or sys.platform == "win32":
        atexit.register(get_startup_callback())
    else:
        signal.signal(signal.SIGTERM, get_startup_callback())
    die()


def print_banner(banner: str):
    print("\033[2J\033[3;1f")
    with open(
        os.path.abspath(
            os.path.join(
                os.path.dirname(__file__),
                "..",
                "assets",
                banner,
            )
        ),
    ) as f:
        print(f.read())
