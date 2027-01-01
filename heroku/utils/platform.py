# ©️ Codrago, 2024-2030
# This file is a part of Heroku Userbot
# 🌐 https://github.com/coddrago/Heroku
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

import contextlib
import logging
import math
import os
import sys
import threading
import time
from datetime import timedelta

import herokutl

parser = herokutl.utils.sanitize_parse_mode("html")
logger = logging.getLogger(__name__)

_PROC_ROOT = "/proc"
_RAM_LOCK = threading.Lock()
_ram_proc = None
_ram_proc_pid = None

_CPU_LOCK = threading.Lock()
_CPU_MIN_INTERVAL = 1.0
_cpu_proc = None
_cpu_proc_pid = None
_cpu_last_sample_ts = 0.0
_cpu_last_host_times: tuple[float, float] | None = None
_cpu_cached_bot = 0.0
_cpu_cached_host = 0.0
_cpu_primed = False

IS_DOCKER = "DOCKER" in os.environ
IS_HIKKAHOST = "HIKKAHOST" in os.environ
IS_MACOS = "com.apple" in os.environ.get("PATH", "")
IS_USERLAND = "userland" in os.environ.get("USER", "")
IS_JAMHOST = "JAMHOST" in os.environ
IS_WSL = False
IS_WINDOWS = False
with contextlib.suppress(Exception):
    from platform import uname

    if "microsoft-standard" in uname().release:
        IS_WSL = True
    elif uname().system == "Windows":
        IS_WINDOWS = True


def get_named_platform() -> str:
    """
    Returns formatted platform name
    :return: Platform name
    """

    with contextlib.suppress(Exception):
        if os.path.isfile("/proc/device-tree/model"):
            with open("/proc/device-tree/model") as f:
                model = f.read().strip()
                if any(board in model for board in ("Orange", "Raspberry")):
                    return model

    match True:

        case _ if IS_WSL:
            return "WSL"

        case _ if IS_WINDOWS:
            return "Windows"

        case _ if IS_MACOS:
            return "MacOS"

        case _ if IS_JAMHOST:
            return "JamHost"

        case _ if IS_USERLAND:
            return "UserLand"

        case _ if IS_HIKKAHOST:
            return "HikkaHost"

        case _ if IS_DOCKER:
            return "Docker"

        case _:
            return "VDS"


def get_named_platform_emoji() -> str:
    """
    Returns emoji for current platform
    """

    with contextlib.suppress(Exception):
        if os.path.isfile("/proc/device-tree/model"):
            with open("/proc/device-tree/model") as f:
                model = f.read()
                if "Orange" in model:
                    return "🍊 "

                if "Raspberry" in model:
                    return "🍇 "
                else:
                    return "?"

    match True:

        case _ if IS_WSL:
            return "🍀 "

        case _ if IS_WINDOWS:
            return "💻 "

        case _ if IS_MACOS:
            return "🍏 "

        case _ if IS_JAMHOST:
            return "🧃 "

        case _ if IS_USERLAND:
            return "🐧 "

        case _ if IS_HIKKAHOST:
            return "🌼 "

        case _ if IS_DOCKER:
            return "🐳 "

        case _:
            return "💎 "


def get_platform_emoji() -> str:
    """
    Returns custom emoji for current platform
    :return: Emoji entity in string
    """

    BASE = "".join(
        (
            "<tg-emoji emoji-id={}>🥶</tg-emoji>",
            "<tg-emoji emoji-id=5451610746251158913>🥶</tg-emoji>",
            "<tg-emoji emoji-id=5449592064377398434>🥶</tg-emoji>",
            "<tg-emoji emoji-id=5451676721243793322>🥶</tg-emoji>",
        )
    )

    return BASE.format(5451886105194440191)


def uptime() -> int:
    """
    Returns userbot uptime in seconds
    """
    current_uptime = round(time.perf_counter() - init_ts)
    return current_uptime


def formatted_uptime() -> str:
    """
    Returns formatted uptime including days if applicable.
    :return: Formatted uptime
    """
    total_seconds = uptime()
    days, remainder = divmod(total_seconds, 86400)
    time_formatted = str(timedelta(seconds=remainder))
    if days > 0:
        return f"{days} day(s), {time_formatted}"
    return time_formatted


def format_duration(
    seconds: float,
    *,
    ms_unit: str = "ms",
    s_unit: str = "s",
) -> str:
    """Format an elapsed duration in seconds, preferring milliseconds under 1s."""
    val = float(seconds)
    if not math.isfinite(val) or val <= 0.0:
        return f"0{ms_unit}"

    if val >= 1.0:
        return f"{val:.2f}{s_unit}"

    ms = val * 1000.0
    if round(ms, 1) < 1.0:
        if round(ms, 2) >= 0.1:
            return f"{ms:.1f}{ms_unit}"
        if round(ms, 2) > 0.0:
            return f"{ms:.2f}{ms_unit}"
        return f"<0.01{ms_unit}"

    if round(ms) < 1000:
        return f"{round(ms)}{ms_unit}"

    return f"{val:.2f}{s_unit}"


def get_duration_units(strings) -> tuple[str, str]:
    """Safely read localized (ms_unit, s_unit) from a Strings proxy or plain dict."""
    if strings is None:
        return ("ms", "s")
    if isinstance(strings, dict):
        ms_unit = strings.get("duration_ms")
        s_unit = strings.get("duration_s")
    else:
        try:
            ms_unit = strings["duration_ms"]
        except (KeyError, TypeError):
            ms_unit = None
        try:
            s_unit = strings["duration_s"]
        except (KeyError, TypeError):
            s_unit = None

    if not isinstance(ms_unit, str) or not ms_unit.strip() or ms_unit.startswith("Unknown strings:"):
        ms_unit = "ms"
    if not isinstance(s_unit, str) or not s_unit.strip() or s_unit.startswith("Unknown strings:"):
        s_unit = "s"
    return (ms_unit, s_unit)


def _clamp_percent(value: float) -> float:
    try:
        val = float(value)
    except (TypeError, ValueError):
        return 0.0
    if not math.isfinite(val):
        return 0.0
    if val < 0.0:
        return 0.0
    if val > 100.0:
        return 100.0
    return val


def _get_logical_cpus(psutil_mod) -> int:
    try:
        return int(psutil_mod.cpu_count() or 1)
    except Exception:
        return 1


def _read_host_cpu_times(psutil_mod) -> tuple[float, float] | None:
    try:
        times = psutil_mod.cpu_times()
        total = float(sum(times))
        idle = float(getattr(times, "idle", 0.0)) + float(
            getattr(times, "iowait", 0.0)
        )
        busy = max(0.0, total - idle)
        if not (math.isfinite(total) and math.isfinite(busy)) or total <= 0.0:
            return None
        return (busy, total)
    except Exception:
        return None


def _rss_bytes(proc) -> int:
    info = proc.memory_info()
    rss = getattr(info, "rss", None)
    return info[0] if rss is None else rss


def _get_ram_process(psutil_mod):
    global _ram_proc, _ram_proc_pid
    pid = os.getpid()
    with _RAM_LOCK:
        if _ram_proc is None or _ram_proc_pid != pid:
            _ram_proc = psutil_mod.Process(pid)
            _ram_proc_pid = pid
        return _ram_proc, pid


def _iter_linux_child_pids(
    root_pid: int, proc_root: str | None = None
) -> list[int] | None:
    """Walk /proc/<pid>/task/*/children recursively without scanning all PIDs."""
    base = _PROC_ROOT if proc_root is None else proc_root
    visited = {root_pid}
    stack = [root_pid]
    child_pids: list[int] = []
    root_children_readable = False

    while stack:
        pid = stack.pop()
        task_dir = os.path.join(base, str(pid), "task")
        try:
            with os.scandir(task_dir) as entries:
                for entry in entries:
                    children_path = os.path.join(entry.path, "children")
                    try:
                        with open(children_path, encoding="ascii") as f:
                            raw = f.read()
                    except OSError:
                        continue
                    if pid == root_pid:
                        root_children_readable = True
                    for token in raw.split():
                        try:
                            cpid = int(token)
                        except ValueError:
                            continue
                        if cpid not in visited:
                            visited.add(cpid)
                            child_pids.append(cpid)
                            stack.append(cpid)
        except OSError:
            if pid == root_pid:
                return None
            continue

    if not root_children_readable:
        return None
    return child_pids


def get_ram_usage() -> float:
    """Returns current process tree memory usage in MB"""
    try:
        import psutil

        current_process, pid = _get_ram_process(psutil)
        total_rss = _rss_bytes(current_process)
        child_pids = (
            _iter_linux_child_pids(pid)
            if sys.platform.startswith("linux")
            else None
        )
        if child_pids is not None:
            for cpid in child_pids:
                try:
                    total_rss += _rss_bytes(psutil.Process(cpid))
                except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
                    continue
        else:
            for child in current_process.children(recursive=True):
                try:
                    total_rss += _rss_bytes(child)
                except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
                    continue
        return round(total_rss / 2.0**20, 1)
    except Exception:
        return 0


def get_ram_usage_system() -> dict:
    """
    Get system-wide RAM usage information
    :return: Dictionary with used, total in MB and percent
    """
    try:
        import psutil

        vm = psutil.virtual_memory()
        return {
            "percent": round(vm.percent, 1),
            "used": round(vm.used / 1024 / 1024),
            "total": round(vm.total / 1024 / 1024),
        }
    except Exception:
        return {"error": "Failed to get RAM usage"}


def get_swap_usage() -> dict:
    """
    Get swap usage information
    :return: Dictionary with used, total in MB and percent, or error string
    """
    try:
        import psutil

        swap = psutil.swap_memory()
        if swap.total == 0:
            return {"error": "Swap is not configured on this system"}
        return {
            "percent": round(swap.percent, 1),
            "used": round(swap.used / 1024 / 1024),
            "total": round(swap.total / 1024 / 1024),
        }
    except Exception:
        return {"error": "Failed to get swap usage"}


def prime_cpu_stats() -> None:
    """Prime non-blocking process and host CPU counters without sleeping."""
    global _cpu_proc, _cpu_proc_pid, _cpu_last_sample_ts, _cpu_last_host_times
    global _cpu_cached_bot, _cpu_cached_host, _cpu_primed

    try:
        import psutil
    except Exception:
        return

    pid = os.getpid()
    with _CPU_LOCK:
        if _cpu_primed and _cpu_proc is not None and _cpu_proc_pid == pid:
            return
        try:
            _cpu_proc = psutil.Process(pid)
            _cpu_proc_pid = pid
            _cpu_cached_bot = 0.0
            _cpu_cached_host = 0.0
            _cpu_last_host_times = None
            with contextlib.suppress(Exception):
                _cpu_proc.cpu_percent(interval=None)
            host_times = _read_host_cpu_times(psutil)
            if host_times is not None:
                _cpu_last_host_times = host_times
                busy, total = host_times
                _cpu_cached_host = _clamp_percent((busy / total) * 100.0)
            else:
                with contextlib.suppress(Exception):
                    _cpu_cached_host = _clamp_percent(
                        psutil.cpu_percent(interval=None)
                    )
            _cpu_primed = True
            _cpu_last_sample_ts = time.monotonic()
        except Exception:
            return


def get_cpu_stats() -> tuple[float, float]:
    """Return non-blocking (bot_cpu_percent, host_cpu_percent) normalized to 0.0..100.0."""
    global _cpu_proc, _cpu_proc_pid, _cpu_last_sample_ts, _cpu_last_host_times
    global _cpu_cached_bot, _cpu_cached_host, _cpu_primed

    try:
        import psutil
    except Exception:
        return (0.0, 0.0)

    pid = os.getpid()
    now = time.monotonic()

    with _CPU_LOCK:
        if not _cpu_primed or _cpu_proc is None or _cpu_proc_pid != pid:
            try:
                _cpu_proc = psutil.Process(pid)
                _cpu_proc_pid = pid
            except Exception:
                return (0.0, 0.0)

            logical_cpus = _get_logical_cpus(psutil)
            bot_val = 0.0
            try:
                raw_proc = _cpu_proc.cpu_percent(interval=None)
                if raw_proc:
                    bot_val = _clamp_percent(float(raw_proc) / logical_cpus)
                else:
                    times = _cpu_proc.cpu_times()
                    elapsed = time.time() - float(_cpu_proc.create_time())
                    if elapsed > 0:
                        bot_val = _clamp_percent(
                            ((float(times.user) + float(times.system)) / elapsed)
                            * 100.0
                            / logical_cpus
                        )
            except Exception:
                bot_val = 0.0

            host_val = 0.0
            host_times = _read_host_cpu_times(psutil)
            if host_times is not None:
                _cpu_last_host_times = host_times
                busy, total = host_times
                host_val = _clamp_percent((busy / total) * 100.0)
            else:
                _cpu_last_host_times = None
                with contextlib.suppress(Exception):
                    host_val = _clamp_percent(psutil.cpu_percent(interval=None))

            _cpu_cached_bot = bot_val
            _cpu_cached_host = host_val
            _cpu_primed = True
            _cpu_last_sample_ts = now
            return (_cpu_cached_bot, _cpu_cached_host)

        if now - _cpu_last_sample_ts >= _CPU_MIN_INTERVAL:
            try:
                logical_cpus = _get_logical_cpus(psutil)
                raw_proc = _cpu_proc.cpu_percent(interval=None)
                _cpu_cached_bot = _clamp_percent(float(raw_proc) / logical_cpus)
            except Exception:
                pass

            host_times = _read_host_cpu_times(psutil)
            if host_times is not None:
                busy, total = host_times
                if _cpu_last_host_times is not None:
                    prev_busy, prev_total = _cpu_last_host_times
                    delta_total = total - prev_total
                    if delta_total > 0.0:
                        _cpu_cached_host = _clamp_percent(
                            ((busy - prev_busy) / delta_total) * 100.0
                        )
                else:
                    _cpu_cached_host = _clamp_percent((busy / total) * 100.0)
                _cpu_last_host_times = host_times
            else:
                with contextlib.suppress(Exception):
                    _cpu_cached_host = _clamp_percent(
                        psutil.cpu_percent(interval=None)
                    )
            _cpu_last_sample_ts = now

        return (_cpu_cached_bot, _cpu_cached_host)


def get_cpu_usage() -> str:
    """Return normalized current process CPU usage percentage string without '%'."""
    bot_cpu, _ = get_cpu_stats()
    return f"{bot_cpu:.2f}"


init_ts = time.perf_counter()

get_platform_name = get_named_platform


def get_ip_address() -> str:
    """
    Get the public IP address
    :return: IP address string
    """
    try:
        import requests

        response = requests.get("https://api.ipify.org?format=json", timeout=5)
        return response.json()["ip"]
    except Exception:
        return "Unknown"


def get_disk_usage() -> dict:
    """
    Get disk usage information
    :return: Dictionary with total, used, free in GB
    """
    try:
        import psutil

        disk = psutil.disk_usage("/")
        return {
            "total": round(disk.total / (1024**3), 2),
            "used": round(disk.used / (1024**3), 2),
            "free": round(disk.free / (1024**3), 2),
            "percent": disk.percent,
        }
    except Exception:
        return {"total": 0, "used": 0, "free": 0, "percent": 0}
