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
import hashlib
import json
import logging
import os
import re
import sqlite3
import stat
import threading
import time
import typing
from pathlib import Path

import orjson

try:
    import redis
except ImportError:
    redis = None

from herokutl.tl.functions.channels import EditTitleRequest
from herokutl.tl.types import Channel, Message, PeerChannel, User

from . import main, utils
from ._internal import (
    key_name_is_secret,
    raw_json_may_contain_secrets,
    register_exit_flusher,
    register_secret_if_named,
    register_secrets,
)
from .pointers import (
    BaseSerializingMiddlewareDict,
    BaseSerializingMiddlewareList,
    NamedTupleMiddlewareDict,
    NamedTupleMiddlewareList,
    PointerDict,
    PointerList,
)
from .tl_cache import CustomTelegramClient
from .types import JSONSerializable

__all__ = [
    "Database",
    "PointerList",
    "PointerDict",
    "NamedTupleMiddlewareDict",
    "NamedTupleMiddlewareList",
    "BaseSerializingMiddlewareDict",
    "BaseSerializingMiddlewareList",
]

logger = logging.getLogger(__name__)

CONTENT_CHANNEL_TITLE = "ratko-userbot"
LEGACY_CONTENT_CHANNEL_TITLE = "heroku-userbot"

_RATKO_OWNER_MIGRATIONS = {
    "ratko.main": "heroku.main",
    "ratko.inline": "heroku.inline",
    "ratko.forums": "heroku.forums",
    "ratko.security": "heroku.security",
    "ratko.translations": "heroku.translations",
    "RatkoBackupMod": "HerokuBackupMod",
    "RatkoConfigMod": "HerokuConfigMod",
    "RatkoInfoMod": "HerokuInfoMod",
    "RatkoPluginSecurity": "HerokuPluginSecurity",
    "RatkoSecurityMod": "HerokuSecurityMod",
    "RatkoSettingsMod": "HerokuSettingsMod",
    "RatkoWebMod": "HerokuWebMod",
}


class NoAssetsChannel(Exception):
    """Raised when trying to read/store asset with no asset channel present"""


class NoContentChannel(Exception):
    """Raised when trying to read/store asset with no content channel present"""


class Database(dict):
    _SQLITE_SIDECARS = ("-wal", "-shm", "-journal")
    _KV_TABLE_SQL = (
        "CREATE TABLE IF NOT EXISTS kv ("
        "owner TEXT NOT NULL, "
        "key TEXT NOT NULL, "
        "value BLOB NOT NULL, "
        "PRIMARY KEY (owner, key)"
        ") WITHOUT ROWID"
    )
    _OWNERS_TABLE_SQL = (
        "CREATE TABLE IF NOT EXISTS owners ("
        "owner TEXT PRIMARY KEY"
        ") WITHOUT ROWID"
    )

    def __init__(self, client: CustomTelegramClient):
        super().__init__()
        self._client: CustomTelegramClient = client
        self._next_revision_call: int = 0
        self._revisions: list[bytes] = []
        self._save_scheduled: bool = False
        self._save_handle: asyncio.Handle | None = None
        self._last_saved_data: bytes | str | bool | None = None
        self._me: User = None
        self._redis: typing.Any = None
        self._saving_task: asyncio.Future = None
        self._writes_blocked: bool = False
        self._write_block_warned: bool = False
        self._corrupt_backup_path: Path | None = None
        self._write_block_reason: str | None = None
        self._redis_dirty: bool = False
        self._redis_save_seq: int = 0
        self._redis_written_seq: int = 0
        self._redis_write_lock = threading.Lock()
        self._sqlite_lock = threading.RLock()
        self._conn: sqlite3.Connection | None = None
        self._saved_cells: dict[tuple[str, str], bytes] = {}
        self._saved_owners: set[str] = set()
        self._dirty_keys: set[tuple[str, str]] = set()
        self._full_sync_needed: bool = False
        self._wal_chmodded: bool = False
        self._replace_corrupt_on_save: bool = False
        self._content_channel_cache: typing.Any = None

        register_exit_flusher(self._flush_pending)

    def __repr__(self):
        return object.__repr__(self)

    def _legacy_json_path(self) -> Path | None:
        db_file = getattr(self, "_db_file", None)
        if db_file is None:
            return None
        db_path = Path(db_file)
        if db_path.suffix == ".db":
            return db_path.with_suffix(".json")
        return None

    @classmethod
    def _chmod_sqlite_files(cls, path: Path) -> None:
        for suffix in ("", *cls._SQLITE_SIDECARS):
            candidate = Path(f"{path}{suffix}")
            if candidate.exists() and not candidate.is_symlink():
                with contextlib.suppress(OSError):
                    os.chmod(candidate, 0o600)

    @classmethod
    def _unlink_sqlite_files(cls, path: Path) -> None:
        for suffix in ("", *cls._SQLITE_SIDECARS):
            candidate = Path(f"{path}{suffix}")
            if candidate.is_symlink():
                continue
            with contextlib.suppress(OSError):
                candidate.unlink(missing_ok=True)

    @classmethod
    def _has_symlink_path_or_sidecar(cls, path: Path) -> Path | None:
        db_path = Path(path)
        if db_path.is_symlink():
            return db_path
        for suffix in cls._SQLITE_SIDECARS:
            sidecar = Path(f"{db_path}{suffix}")
            if sidecar.is_symlink():
                return sidecar
        return None

    @classmethod
    def _open_sqlite(
        cls,
        path: Path,
        *,
        create_schema: bool = True,
    ) -> sqlite3.Connection:
        db_path = Path(path)
        if db_path.is_symlink():
            raise ValueError(f"Refusing to open DB through a symlink: {db_path}")
        for suffix in cls._SQLITE_SIDECARS:
            sidecar = Path(f"{db_path}{suffix}")
            if sidecar.is_symlink():
                raise ValueError(
                    f"Refusing to open DB with symlinked sidecar: {sidecar}"
                )

        db_path.parent.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(
            str(db_path),
            timeout=30.0,
            isolation_level=None,
            check_same_thread=False,
        )
        try:
            conn.execute("PRAGMA busy_timeout=5000")
            if create_schema:
                conn.execute("PRAGMA journal_mode=WAL")
                conn.execute("PRAGMA synchronous=NORMAL")
                conn.execute(cls._KV_TABLE_SQL)
                conn.execute(cls._OWNERS_TABLE_SQL)
                cls._chmod_sqlite_files(db_path)
        except BaseException:
            with contextlib.suppress(Exception):
                conn.close()
            raise
        return conn

    def _get_sqlite_lock(self) -> threading.RLock:
        lock = getattr(self, "_sqlite_lock", None)
        if lock is None:
            lock = threading.RLock()
            self._sqlite_lock = lock
        return lock

    def _ensure_conn(self) -> sqlite3.Connection:
        with self._get_sqlite_lock():
            db_path = Path(self._db_file)
            if self._conn is not None and not db_path.exists():
                self.close()
            if self._conn is None:
                self._conn = self._open_sqlite(db_path, create_schema=True)
                self._wal_chmodded = False
            return self._conn

    def close(self) -> None:
        """Checkpoint WAL and close the local SQLite connection if open."""
        self._content_channel_cache = None
        with self._get_sqlite_lock():
            conn = getattr(self, "_conn", None)
            if conn is None:
                return
            self._conn = None
            self._wal_chmodded = False
            try:
                with contextlib.suppress(sqlite3.Error):
                    conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            finally:
                with contextlib.suppress(sqlite3.Error):
                    conn.close()

    def _abort_transaction(self, conn: sqlite3.Connection | None) -> None:
        if conn is None:
            return
        with self._get_sqlite_lock():
            rollback_failed = False
            try:
                in_tx = getattr(conn, "in_transaction", True)
            except Exception:
                in_tx = False
                rollback_failed = True
            if in_tx:
                try:
                    conn.execute("ROLLBACK")
                except Exception:
                    rollback_failed = True
            still_in_tx = False
            if not rollback_failed:
                try:
                    still_in_tx = bool(getattr(conn, "in_transaction", False))
                except Exception:
                    still_in_tx = True
            if rollback_failed or still_in_tx:
                if conn is self._conn:
                    self.close()
                else:
                    with contextlib.suppress(Exception):
                        conn.close()

    @staticmethod
    def _serialize_snapshot_cells(
        data: dict,
    ) -> tuple[dict[tuple[str, str], bytes], set[str]]:
        cells: dict[tuple[str, str], bytes] = {}
        owners: set[str] = set()
        for owner, section in data.items():
            owners.add(owner)
            for key, value in section.items():
                cells[(owner, key)] = orjson.dumps(
                    value, option=orjson.OPT_NON_STR_KEYS
                )
        return cells, owners

    @classmethod
    def _write_sqlite_cells_atomic(
        cls,
        path: Path,
        cells: dict[tuple[str, str], bytes],
        owners: set[str],
        *,
        open_sqlite=None,
    ) -> None:
        """Atomically write a complete SQLite WAL DB via a private 0o600 temp sibling."""
        target = Path(path)
        bad_symlink = cls._has_symlink_path_or_sidecar(target)
        if bad_symlink is not None:
            raise ValueError(
                f"Refusing to write DB through symlink: {bad_symlink}"
            )

        target.parent.mkdir(parents=True, exist_ok=True)
        flags = (
            os.O_CREAT
            | os.O_EXCL
            | os.O_RDWR
            | getattr(os, "O_NOFOLLOW", 0)
        )
        tmp_path = None
        for attempt in range(100):
            candidate = target.parent / (
                f".{target.name}.{os.getpid()}-{threading.get_ident()}-"
                f"{time.time_ns()}-{attempt}.tmp"
            )
            try:
                fd = os.open(candidate, flags, 0o600)
            except FileExistsError:
                continue
            try:
                if hasattr(os, "fchmod"):
                    with contextlib.suppress(OSError):
                        os.fchmod(fd, 0o600)
            finally:
                os.close(fd)
            tmp_path = candidate
            break

        if tmp_path is None:
            raise OSError(f"Failed to allocate unique temporary DB file for {target}")

        opener = cls._open_sqlite if open_sqlite is None else open_sqlite
        rows = [(owner, key, blob) for (owner, key), blob in cells.items()]
        owner_rows = [(owner,) for owner in sorted(owners)]

        conn = None
        try:
            conn = opener(tmp_path, create_schema=True)
            conn.execute("BEGIN IMMEDIATE")
            conn.execute("DELETE FROM kv")
            conn.execute("DELETE FROM owners")
            if owner_rows:
                conn.executemany(
                    "INSERT OR IGNORE INTO owners (owner) VALUES (?)",
                    owner_rows,
                )
            if rows:
                conn.executemany(
                    "INSERT OR REPLACE INTO kv (owner, key, value) VALUES (?, ?, ?)",
                    rows,
                )
            conn.execute("COMMIT")
            checkpoint = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
            if (
                checkpoint is None
                or checkpoint[0] != 0
                or checkpoint[1] < 0
                or checkpoint[1] != checkpoint[2]
            ):
                raise RuntimeError(
                    f"SQLite WAL checkpoint failed or incomplete: {checkpoint!r}"
                )
            conn.close()
            conn = None

            with contextlib.suppress(OSError):
                os.chmod(tmp_path, 0o600)
            with open(tmp_path, "rb") as handle:
                os.fsync(handle.fileno())

            bad_symlink = cls._has_symlink_path_or_sidecar(target)
            if bad_symlink is not None:
                raise ValueError(
                    f"Refusing to write DB through symlink: {bad_symlink}"
                )
            for suffix in cls._SQLITE_SIDECARS:
                sidecar = Path(f"{target}{suffix}")
                if not sidecar.is_symlink():
                    with contextlib.suppress(OSError):
                        sidecar.unlink(missing_ok=True)

            os.replace(tmp_path, target)

            for suffix in cls._SQLITE_SIDECARS:
                tmp_sidecar = Path(f"{tmp_path}{suffix}")
                if not tmp_sidecar.is_symlink():
                    with contextlib.suppress(OSError):
                        tmp_sidecar.unlink(missing_ok=True)

            cls._chmod_sqlite_files(target)
            if hasattr(os, "O_DIRECTORY"):
                with contextlib.suppress(OSError):
                    directory = os.open(target.parent, os.O_DIRECTORY)
                    try:
                        os.fsync(directory)
                    finally:
                        os.close(directory)
        except BaseException:
            if conn is not None:
                with contextlib.suppress(Exception):
                    if getattr(conn, "in_transaction", True):
                        conn.execute("ROLLBACK")
                with contextlib.suppress(Exception):
                    conn.close()
            cls._unlink_sqlite_files(tmp_path)
            raise

    @classmethod
    def write_sqlite_snapshot(cls, path: Path, data: dict) -> None:
        """Write a complete validated database dict into a fresh SQLite WAL DB atomically."""
        if not cls._validate_db_schema(data):
            raise ValueError("Invalid database schema")
        cells, owners = cls._serialize_snapshot_cells(data)
        cls._write_sqlite_cells_atomic(path, cells, owners)

    @staticmethod
    def _cell_digest(blob: bytes) -> bytes:
        return hashlib.sha256(blob).digest()

    def _block_writes(self, reason: str, backup: Path | None = None) -> None:
        self._writes_blocked = True
        self._write_block_warned = False
        self._corrupt_backup_path = backup
        self._write_block_reason = reason

    def _clear_write_block(self) -> None:
        self._writes_blocked = False
        self._write_block_warned = False
        self._corrupt_backup_path = None
        self._write_block_reason = None

    def unblock_writes(self) -> None:
        """Lift write protection after an explicit recovery/restore operation."""
        with self._get_sqlite_lock():
            self._clear_write_block()
            if self._conn is None and not self._redis:
                self._replace_corrupt_on_save = True
                self._last_saved_data = None
                self._full_sync_needed = True

    def _warn_writes_blocked(self) -> None:
        if not self._write_block_warned:
            self._write_block_warned = True
            logger.warning(
                "Database writes are blocked after a load failure; "
                "refusing to overwrite persisted data"
            )

    @staticmethod
    def _validate_db_schema(data: typing.Any) -> bool:
        """Validate that parsed DB data is a dict of {str: dict} sections."""
        if not isinstance(data, dict):
            return False
        for owner, section in data.items():
            if not isinstance(owner, str) or not isinstance(section, dict):
                return False
            if any(not isinstance(subkey, str) for subkey in section):
                return False
        return True

    @staticmethod
    def _write_exclusive_copy(raw: bytes, target: Path) -> bool:
        """Write raw bytes to target using O_CREAT|O_EXCL|O_NOFOLLOW, 0o600, and fsync."""
        flags = (
            os.O_WRONLY
            | os.O_CREAT
            | os.O_EXCL
            | getattr(os, "O_NOFOLLOW", 0)
        )
        try:
            fd = os.open(target, flags, 0o600)
        except OSError:
            logger.exception("Failed to create corrupt database backup %s", target)
            return False

        try:
            handle = os.fdopen(fd, "wb")
        except OSError:
            with contextlib.suppress(OSError):
                os.close(fd)
            with contextlib.suppress(OSError):
                target.unlink(missing_ok=True)
            logger.exception("Failed to open corrupt database backup %s", target)
            return False

        try:
            with handle:
                handle.write(raw)
                handle.flush()
                if hasattr(os, "fchmod"):
                    os.fchmod(handle.fileno(), 0o600)
                os.fsync(handle.fileno())
            if not hasattr(os, "fchmod"):
                os.chmod(target, 0o600)
        except OSError:
            with contextlib.suppress(OSError):
                target.unlink(missing_ok=True)
            logger.exception("Failed to write corrupt database backup %s", target)
            return False

        return True

    def _backup_corrupt_file(
        self, source_path: Path | None = None
    ) -> Path | None:
        """Preserve a corrupt local DB file (and SQLite sidecars) as a 0o600 .corrupt-* copy."""
        db_file = (
            source_path if source_path is not None else getattr(self, "_db_file", None)
        )
        if db_file is None:
            return None
        db_path = Path(db_file)
        if db_path.is_symlink():
            logger.error("Refusing to back up symlinked database file %s", db_path)
            return None

        try:
            raw = db_path.read_bytes()
        except OSError:
            logger.exception(
                "Failed to read corrupt database file %s for backup", db_path
            )
            return None

        timestamp = time.strftime("%Y%m%d-%H%M%S")
        base_name = f"{db_path.name}.corrupt-{timestamp}"
        flags = (
            os.O_WRONLY
            | os.O_CREAT
            | os.O_EXCL
            | getattr(os, "O_NOFOLLOW", 0)
        )
        backup_path = None
        fd = None
        for counter in range(1000):
            suffix = "" if counter == 0 else f"-{counter}"
            candidate = db_path.parent / f"{base_name}{suffix}"
            try:
                fd = os.open(candidate, flags, 0o600)
                backup_path = candidate
                break
            except FileExistsError:
                continue
            except OSError:
                logger.exception(
                    "Failed to create corrupt database backup %s", candidate
                )
                return None

        if fd is None or backup_path is None:
            logger.error(
                "Failed to allocate unique corrupt backup path for %s", db_path
            )
            return None

        try:
            handle = os.fdopen(fd, "wb")
        except OSError:
            with contextlib.suppress(OSError):
                os.close(fd)
            with contextlib.suppress(OSError):
                backup_path.unlink(missing_ok=True)
            logger.exception(
                "Failed to open corrupt database backup %s", backup_path
            )
            return None

        try:
            with handle:
                handle.write(raw)
                handle.flush()
                if hasattr(os, "fchmod"):
                    os.fchmod(handle.fileno(), 0o600)
                os.fsync(handle.fileno())
            if not hasattr(os, "fchmod"):
                os.chmod(backup_path, 0o600)
        except OSError:
            with contextlib.suppress(OSError):
                backup_path.unlink(missing_ok=True)
            logger.exception(
                "Failed to write corrupt database backup %s", backup_path
            )
            return None

        if db_path.suffix == ".db":
            for sidecar in self._SQLITE_SIDECARS:
                sidecar_src = Path(f"{db_path}{sidecar}")
                if (
                    sidecar_src.is_symlink()
                    or not sidecar_src.exists()
                    or not sidecar_src.is_file()
                ):
                    continue
                try:
                    sidecar_raw = sidecar_src.read_bytes()
                except OSError:
                    logger.exception(
                        "Failed to read corrupt database sidecar %s for backup",
                        sidecar_src,
                    )
                    continue
                self._write_exclusive_copy(
                    sidecar_raw, Path(f"{backup_path}{sidecar}")
                )

        if hasattr(os, "O_DIRECTORY"):
            with contextlib.suppress(OSError):
                directory = os.open(backup_path.parent, os.O_DIRECTORY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)

        return backup_path

    @staticmethod
    def _archive_migrated_json(legacy_json: Path) -> Path | None:
        """Rename a migrated legacy JSON file to a non-clobbering .migrated sibling."""
        candidate = legacy_json.with_name(f"{legacy_json.name}.migrated")
        if candidate.exists() or candidate.is_symlink():
            timestamp = time.strftime("%Y%m%d-%H%M%S")
            base_name = f"{legacy_json.name}.migrated-{timestamp}"
            candidate = None
            for counter in range(1000):
                suffix = "" if counter == 0 else f"-{counter}"
                probe = legacy_json.parent / f"{base_name}{suffix}"
                if not probe.exists() and not probe.is_symlink():
                    candidate = probe
                    break
            if candidate is None:
                logger.warning(
                    "Could not allocate unique .migrated filename for %s", legacy_json
                )
                return None

        try:
            with contextlib.suppress(OSError):
                os.chmod(legacy_json, 0o600)
            legacy_json.rename(candidate)
            with contextlib.suppress(OSError):
                os.chmod(candidate, 0o600)
        except OSError:
            logger.warning(
                "Failed to rename migrated legacy database %s to %s",
                legacy_json,
                candidate,
                exc_info=True,
            )
            return None
        return candidate

    def _has_active_saving_task(self) -> bool:
        task = self._saving_task
        if task is None:
            return False
        done = getattr(task, "done", None)
        if callable(done) and done():
            return False
        get_loop = getattr(task, "get_loop", None)
        if callable(get_loop):
            try:
                if get_loop().is_closed():
                    return False
            except RuntimeError:
                return False
        return True

    def _cancel_saving_task(self) -> None:
        task = self._saving_task
        self._saving_task = None
        if task is None:
            return
        done = getattr(task, "done", None)
        if callable(done) and done():
            return
        get_loop = getattr(task, "get_loop", None)
        if callable(get_loop):
            with contextlib.suppress(RuntimeError):
                if get_loop().is_closed():
                    return
        cancel = getattr(task, "cancel", None)
        if callable(cancel):
            with contextlib.suppress(RuntimeError):
                cancel()

    def _cancel_save_handle(self) -> None:
        handle = self._save_handle
        self._save_handle = None
        if handle is None:
            return
        cancel = getattr(handle, "cancel", None)
        if callable(cancel):
            with contextlib.suppress(RuntimeError):
                cancel()

    def _redis_save_sync(
        self, payload: str | None = None, seq: int | None = None
    ) -> bool:
        if payload is None:
            payload = json.dumps(self, ensure_ascii=True)
        with self._redis_write_lock:
            if seq is not None and seq < self._redis_written_seq:
                return False
            with self._redis.pipeline() as pipe:
                pipe.set(str(self._client.tg_id), payload)
                pipe.execute()
            if seq is not None and seq > self._redis_written_seq:
                self._redis_written_seq = seq
            return True

    async def remote_force_save(self) -> bool:
        """Force save database to remote endpoint without waiting"""
        if not self._redis:
            return False
        if self._writes_blocked:
            self._warn_writes_blocked()
            return False

        self._redis_save_seq += 1
        seq = self._redis_save_seq
        payload = json.dumps(self, ensure_ascii=True)
        await utils.run_sync(self._redis_save_sync, payload, seq)
        if self._redis_save_seq == seq:
            self._redis_dirty = False
        logger.debug("Published db to Redis")
        return True

    async def _redis_save(self) -> bool:
        """Save database to redis"""
        try:
            while self._redis and not self._writes_blocked:
                await asyncio.sleep(5)
                if not self._redis or self._writes_blocked:
                    return False

                seq = self._redis_save_seq
                payload = json.dumps(self, ensure_ascii=True)
                await utils.run_sync(self._redis_save_sync, payload, seq)
                if self._redis_save_seq == seq or (
                    not self._redis_dirty
                    and self._redis_written_seq >= self._redis_save_seq
                ):
                    if self._redis_save_seq == seq:
                        self._redis_dirty = False
                    logger.debug("Published db to Redis")
                    return True
                self._redis_dirty = True
            return False
        except Exception:
            self._redis_dirty = True
            logger.exception("Failed to publish db to Redis")
            return False
        finally:
            get_current = getattr(asyncio, "current_task", None)
            if callable(get_current):
                try:
                    current = get_current()
                except RuntimeError:
                    current = None
            else:
                current = None
            future_type = getattr(asyncio, "Future", None)
            if (
                current is None
                or self._saving_task is current
                or future_type is None
                or not isinstance(self._saving_task, future_type)
            ):
                self._saving_task = None

    async def redis_init(self) -> bool:
        """Init redis database"""
        if REDIS_URI := (
            os.environ.get("REDIS_URL") or main.get_config_key("redis_uri")
        ):
            if redis is None:
                raise RuntimeError(
                    "Redis is configured but the redis Python package is not installed"
                )
            self._redis = redis.Redis.from_url(REDIS_URI)
        else:
            return False

    async def init(self):
        """Asynchronous initialization unit"""
        if os.environ.get("REDIS_URL") or main.get_config_key("redis_uri"):
            await self.redis_init()

        self._db_file = main.BASE_PATH / f"config-{self._client.tg_id}.db"
        self.read()
        if self._migrate_ratko_owners():
            self.save()

    def _migrate_ratko_owners(self) -> bool:
        changed = False
        for old_owner, current_owner in _RATKO_OWNER_MIGRATIONS.items():
            old_data = dict.get(self, old_owner)
            if not isinstance(old_data, dict):
                continue

            current_data = dict.get(self, current_owner, {})
            if not isinstance(current_data, dict):
                current_data = {}

            self[current_owner] = {**current_data, **old_data}
            del self[old_owner]
            changed = True

        main_data = dict.get(self, "heroku.main")
        if isinstance(main_data, dict) and main_data.pop(
            "remove_core_protection", None
        ) is not None:
            changed = True

        forums_data = dict.get(self, "heroku.forums")
        forums_cache = (
            forums_data.get("forums_cache") if isinstance(forums_data, dict) else None
        )
        if isinstance(forums_cache, dict) and LEGACY_CONTENT_CHANNEL_TITLE in forums_cache:
            legacy_cache = forums_cache.pop(LEGACY_CONTENT_CHANNEL_TITLE)
            current_cache = forums_cache.get(CONTENT_CHANNEL_TITLE, {})
            if not isinstance(legacy_cache, dict):
                legacy_cache = {}
            if not isinstance(current_cache, dict):
                current_cache = {}
            forums_cache[CONTENT_CHANNEL_TITLE] = {**legacy_cache, **current_cache}
            changed = True

        return changed

    async def _normalize_content_channel_title(self, content_channel):
        if (
            getattr(content_channel, "title", "").lower()
            != LEGACY_CONTENT_CHANNEL_TITLE
        ):
            return content_channel

        try:
            await self._client(
                EditTitleRequest(
                    channel=content_channel,
                    title=CONTENT_CHANNEL_TITLE,
                )
            )
            content_channel.title = CONTENT_CHANNEL_TITLE
        except Exception:
            logger.exception("Failed to rename the legacy Ratko content channel")

        return content_channel

    @staticmethod
    def _normalize_channel_id(channel_id: typing.Any) -> int | None:
        if isinstance(channel_id, bool) or channel_id is None:
            return None
        try:
            cid = int(channel_id)
        except (TypeError, ValueError):
            return None
        if cid == 0:
            return None
        text = str(cid)
        if text.startswith("-100") and len(text) > 4:
            cid = int(text[4:])
        elif cid < 0:
            cid = -cid
        return cid or None

    async def ensure_content_channel(self, force: bool = False):
        existing_channel_id = self.get("heroku.forums", "channel_id", None)
        normalized_existing_id = self._normalize_channel_id(existing_channel_id)
        if force:
            self._content_channel_cache = None
        else:
            cached_channel = getattr(self, "_content_channel_cache", None)
            if (
                normalized_existing_id
                and cached_channel is not None
                and getattr(cached_channel, "id", None) == normalized_existing_id
            ):
                inline = getattr(self._client, "heroku_inline", None)
                if getattr(inline, "init_complete", False):
                    await utils.invite_inline_bot(self._client, cached_channel)
                return cached_channel

        content_channel = None
        titled_channel = None
        invalid_existing_id = False

        if normalized_existing_id:
            try:
                candidate = await self._client.get_entity(
                    PeerChannel(normalized_existing_id)
                )
            except Exception:
                candidate = None

            if candidate is not None:
                if not isinstance(candidate, Channel):
                    candidate = None
                elif getattr(candidate, "left", False):
                    invalid_existing_id = True
                    logger.warning(
                        "Saved content channel ID %s was left; resetting it",
                        existing_channel_id,
                    )
                elif await utils.is_private_asset_channel(
                    self._client, candidate, allow_participants=True
                ):
                    content_channel = candidate
                    logger.debug(
                        "Found existing content channel with ID %s in database",
                        normalized_existing_id,
                    )
                else:
                    invalid_existing_id = True
                    logger.warning(
                        "Saved content channel ID %s is not a private asset "
                        "channel; resetting it",
                        existing_channel_id,
                    )

        if content_channel is None:
            async for dialog in self._client.iter_dialogs():
                dialog_id = getattr(dialog.entity, "id", None)
                dialog_title = (dialog.title or "").lower()
                if normalized_existing_id and dialog_id == normalized_existing_id:
                    if invalid_existing_id:
                        continue
                    if (
                        not isinstance(dialog.entity, Channel)
                        or getattr(dialog.entity, "left", False)
                        or not await utils.is_private_asset_channel(
                            self._client, dialog.entity, allow_participants=True
                        )
                    ):
                        logger.warning(
                            "Saved content channel ID %s is not a private asset "
                            "channel; resetting it",
                            existing_channel_id,
                        )
                        continue
                    content_channel = dialog.entity
                    logger.debug(
                        "Found existing content channel with ID %s in database",
                        normalized_existing_id,
                    )
                    break
                if dialog_title in {
                    CONTENT_CHANNEL_TITLE,
                    LEGACY_CONTENT_CHANNEL_TITLE,
                } and await utils.is_private_asset_channel(
                    self._client, dialog.entity, allow_participants=True
                ):
                    titled_channel = dialog.entity

        if not content_channel and titled_channel:
            content_channel = titled_channel
            logger.debug(
                "Found existing channel '%s' with ID %s",
                content_channel.title,
                content_channel.id,
            )

        if existing_channel_id and not content_channel:
            logger.warning(
                "Saved content channel ID %s is unavailable or unsafe; "
                "creating a new channel",
                existing_channel_id,
            )
            self.set("heroku.forums", "channel_id", None)
            self.set("heroku.forums", "forum_id", None)
            self.set("heroku.forums", "forums_cache", {CONTENT_CHANNEL_TITLE: {}})

        if content_channel:
            content_channel = await self._normalize_content_channel_title(
                content_channel
            )

        if not content_channel:
            content_channel, _ = await utils.asset_channel(
                client=self._client,
                title=CONTENT_CHANNEL_TITLE,
                description="Content related to Ratko will be here",
                silent=True,
                invite_bot=bool(
                    getattr(
                        getattr(self._client, "heroku_inline", None),
                        "init_complete",
                        False,
                    )
                ),
                avatar="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
                forum=True,
                hide_general=True,
                _folder="Ratko",
                allow_participants=True,
            )
        content_channel_id = int(content_channel.id)
        self.set("heroku.forums", "channel_id", content_channel_id)
        self.set("heroku.forums", "forum_id", content_channel_id)
        self._content_channel_cache = content_channel

        inline = getattr(self._client, "heroku_inline", None)
        if getattr(inline, "init_complete", False):
            await utils.invite_inline_bot(self._client, content_channel)

        return content_channel

    def read(self):
        """Read database and stores it in self"""
        if self._redis:
            try:
                raw = self._redis.get(str(self._client.tg_id))
            except Exception:
                self._block_writes("Redis read/validation failed")
                logger.exception(
                    "Error reading redis database; blocking writes to prevent data loss"
                )
                return

            if raw is None:
                logger.debug(
                    "Redis database key not found for %s, starting with empty database",
                    self._client.tg_id,
                )
                self._clear_write_block()
                return

            try:
                if isinstance(raw, (bytes, bytearray)):
                    text = raw.decode("utf-8")
                elif isinstance(raw, str):
                    text = raw
                else:
                    raise TypeError(
                        f"Unexpected Redis value type: {type(raw).__name__}"
                    )
                parsed = json.loads(text)
            except Exception:
                self._block_writes("Redis read/validation failed")
                logger.exception(
                    "Error decoding redis database; blocking writes to prevent data loss"
                )
                return

            if not self._validate_db_schema(parsed):
                self._block_writes("Redis read/validation failed")
                logger.error(
                    "Redis database schema is invalid; blocking writes to prevent data loss"
                )
                return

            self._clear_write_block()
            self._update_from_read(parsed)
            return

        with self._get_sqlite_lock():
            self._read_local()

    def _read_local(self) -> None:
        self.close()
        db_path = Path(self._db_file)
        legacy_json = self._legacy_json_path()

        # Case A: SQLite database file exists (or is a symlink)
        if db_path.exists() or db_path.is_symlink():
            if db_path.is_symlink() or any(
                Path(f"{db_path}{suffix}").is_symlink()
                for suffix in self._SQLITE_SIDECARS
            ):
                self._block_writes("unsafe symlink database path")
                logger.error(
                    "Refusing to open symlinked database file %s; blocking writes "
                    "to prevent data loss",
                    db_path,
                )
                return

            try:
                st = db_path.stat()
                if not stat.S_ISREG(st.st_mode):
                    raise OSError(f"Database path is not a regular file: {db_path}")
                with open(db_path, "rb") as handle:
                    header = handle.read(16)
            except OSError:
                self._block_writes("SQLite database read error")
                logger.exception(
                    "Database read failed! Blocked writes to prevent data loss"
                )
                return

            if st.st_size == 0 or header != b"SQLite format 3\x00":
                backup = self._backup_corrupt_file(db_path)
                self._block_writes(
                    (
                        "empty SQLite database"
                        if st.st_size == 0
                        else "corrupt SQLite database"
                    ),
                    backup=backup,
                )
                reason = (
                    "Database file is empty (0 bytes)"
                    if st.st_size == 0
                    else "Database file is not a valid SQLite database"
                )
                if backup is not None:
                    logger.error(
                        "%s! Saved corrupt copy to %s and blocked writes to "
                        "prevent data loss",
                        reason,
                        backup,
                    )
                else:
                    logger.error(
                        "%s! Blocked writes to prevent data loss",
                        reason,
                    )
                return

            conn = None
            try:
                conn = self._open_sqlite(db_path, create_schema=False)
                check = conn.execute("PRAGMA quick_check").fetchall()
                if check != [("ok",)]:
                    raise ValueError(f"SQLite quick_check failed: {check!r}")
                table = conn.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='kv'"
                ).fetchone()
                if table is None:
                    raise ValueError("SQLite database is missing required 'kv' table")
                has_owners_table = (
                    conn.execute(
                        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='owners'"
                    ).fetchone()
                    is not None
                )
                parsed: dict[str, dict[str, typing.Any]] = {}
                saved_cells: dict[tuple[str, str], bytes] = {}
                table_owners: set[str] = set()
                saved_owners: set[str] = set()
                key_is_secret = globals().get("key_name_is_secret")
                raw_may_contain_secrets = globals().get("raw_json_may_contain_secrets")
                secret_candidates: dict[str, dict[str, typing.Any]] | None = (
                    {}
                    if key_is_secret is not None and raw_may_contain_secrets is not None
                    else None
                )
                owner_secret_cache: dict[str, bool] = {}
                containers = (dict, list, tuple)
                if has_owners_table:
                    for (owner,) in conn.execute("SELECT owner FROM owners").fetchall():
                        if not isinstance(owner, str):
                            raise ValueError(
                                f"Invalid SQLite owner key type: {type(owner).__name__}"
                            )
                        parsed.setdefault(owner, {})
                        table_owners.add(owner)
                        saved_owners.add(owner)
                rows = conn.execute("SELECT owner, key, value FROM kv").fetchall()
                for owner, key, raw_value in rows:
                    if not isinstance(owner, str) or not isinstance(key, str):
                        raise ValueError(
                            "Invalid SQLite kv key types: "
                            f"{type(owner).__name__}, {type(key).__name__}"
                        )
                    if isinstance(raw_value, memoryview):
                        raw_bytes = raw_value.tobytes()
                    elif isinstance(raw_value, (bytes, bytearray)):
                        raw_bytes = bytes(raw_value)
                    elif isinstance(raw_value, str):
                        raw_bytes = raw_value.encode("utf-8")
                    else:
                        raise ValueError(
                            f"Invalid SQLite kv value type: {type(raw_value).__name__}"
                        )
                    decoded = orjson.loads(raw_bytes)
                    parsed.setdefault(owner, {})[key] = decoded
                    saved_cells[(owner, key)] = self._cell_digest(raw_bytes)
                    saved_owners.add(owner)
                    if secret_candidates is not None:
                        owner_is_secret = owner_secret_cache.get(owner)
                        if owner_is_secret is None:
                            owner_is_secret = key_is_secret(owner)
                            owner_secret_cache[owner] = owner_is_secret
                        if (
                            owner_is_secret
                            or key_is_secret(key)
                            or (
                                isinstance(decoded, containers)
                                and raw_may_contain_secrets(raw_bytes)
                            )
                        ):
                            secret_candidates.setdefault(owner, {})[key] = decoded
            except (
                sqlite3.Error,
                orjson.JSONDecodeError,
                UnicodeDecodeError,
                RecursionError,
                ValueError,
                OSError,
            ) as exc:
                backup = (
                    None
                    if isinstance(exc, OSError)
                    else self._backup_corrupt_file(db_path)
                )
                if conn is not None:
                    with contextlib.suppress(sqlite3.Error):
                        conn.close()
                self._block_writes(
                    (
                        "SQLite database read error"
                        if isinstance(exc, OSError)
                        else "corrupt SQLite database"
                    ),
                    backup=backup,
                )
                if backup is not None:
                    logger.exception(
                        "Database read failed! Saved corrupt copy to %s and blocked "
                        "writes to prevent data loss",
                        backup,
                    )
                else:
                    logger.exception(
                        "Database read failed! Blocked writes to prevent data loss"
                    )
                return

            if not self._validate_db_schema(parsed):
                backup = self._backup_corrupt_file(db_path)
                with contextlib.suppress(sqlite3.Error):
                    conn.close()
                self._block_writes("invalid SQLite database schema", backup=backup)
                if backup is not None:
                    logger.error(
                        "Database schema is invalid! Saved corrupt copy to %s and "
                        "blocked writes to prevent data loss",
                        backup,
                    )
                else:
                    logger.error(
                        "Database schema is invalid! Blocked writes to prevent data loss"
                    )
                return

            missing_owners = saved_owners - table_owners
            try:
                conn.execute("PRAGMA journal_mode=WAL")
                conn.execute("PRAGMA synchronous=NORMAL")
                if not has_owners_table or missing_owners:
                    conn.execute("BEGIN IMMEDIATE")
                    conn.execute(self._OWNERS_TABLE_SQL)
                    if missing_owners:
                        conn.executemany(
                            "INSERT OR IGNORE INTO owners (owner) VALUES (?)",
                            [(owner,) for owner in sorted(missing_owners)],
                        )
                    conn.execute("COMMIT")
                self._chmod_sqlite_files(db_path)
            except BaseException as exc:
                self._abort_transaction(conn)
                if not isinstance(exc, Exception):
                    with contextlib.suppress(Exception):
                        conn.close()
                    raise
                backup = self._backup_corrupt_file(db_path)
                with contextlib.suppress(sqlite3.Error):
                    conn.close()
                self._block_writes("corrupt SQLite database", backup=backup)
                if backup is not None:
                    logger.exception(
                        "Database WAL setup failed! Saved corrupt copy to %s and "
                        "blocked writes to prevent data loss",
                        backup,
                    )
                else:
                    logger.exception(
                        "Database WAL setup failed! Blocked writes to prevent data loss"
                    )
                return

            self._conn = conn
            self._wal_chmodded = True
            self._clear_write_block()
            self._update_from_read(parsed, secret_scan_data=secret_candidates)
            self._saved_cells = saved_cells
            self._saved_owners = saved_owners
            self._dirty_keys.clear()
            self._full_sync_needed = False
            self._last_saved_data = True
            return

        # Case B: No .db yet, but legacy config-<id>.json exists -> migrate automatically
        if legacy_json is not None and (
            legacy_json.exists() or legacy_json.is_symlink()
        ):
            if legacy_json.is_symlink():
                self._block_writes("unsafe symlink database path")
                logger.error(
                    "Refusing to migrate symlinked legacy database file %s; "
                    "blocking writes to prevent data loss",
                    legacy_json,
                )
                return

            bad_symlink = self._has_symlink_path_or_sidecar(db_path)
            if bad_symlink is not None:
                self._block_writes("unsafe symlink database path")
                logger.error(
                    "Refusing to migrate legacy database with symlinked target/sidecar %s; "
                    "blocking writes to prevent data loss",
                    bad_symlink,
                )
                return

            try:
                db = legacy_json.read_text(encoding="utf-8")
                if re.search(r'"(hikka\.)(\S+\":)', db):
                    logging.warning("Converting db after update")
                    db = re.sub(
                        r"(hikka\.)(\S+\":)", lambda m: "heroku." + m.group(2), db
                    )
                if re.search(r'"(legacy\.)(\S+\":)', db):
                    logging.warning("Converting db after update")
                    db = re.sub(
                        r"(legacy\.)(\S+\":)", lambda m: "heroku." + m.group(2), db
                    )
                parsed = json.loads(db)
            except (
                json.decoder.JSONDecodeError,
                UnicodeDecodeError,
                OSError,
                RecursionError,
            ) as exc:
                backup = (
                    None
                    if isinstance(exc, OSError)
                    else self._backup_corrupt_file(legacy_json)
                )
                self._block_writes(
                    (
                        "legacy JSON database read error"
                        if isinstance(exc, OSError)
                        else "corrupt legacy JSON database"
                    ),
                    backup=backup,
                )
                if backup is not None:
                    logger.exception(
                        "Legacy database read failed! Saved corrupt copy to %s and "
                        "blocked writes to prevent data loss",
                        backup,
                    )
                else:
                    logger.exception(
                        "Legacy database read failed! Blocked writes to prevent data loss"
                    )
                return

            if not self._validate_db_schema(parsed):
                backup = self._backup_corrupt_file(legacy_json)
                self._block_writes("corrupt legacy JSON database", backup=backup)
                if backup is not None:
                    logger.error(
                        "Legacy database schema is invalid! Saved corrupt copy to %s "
                        "and blocked writes to prevent data loss",
                        backup,
                    )
                else:
                    logger.error(
                        "Legacy database schema is invalid! Blocked writes to prevent "
                        "data loss"
                    )
                return

            try:
                raw_cells, saved_owners = self._serialize_snapshot_cells(parsed)
                self._write_sqlite_cells_atomic(
                    db_path,
                    raw_cells,
                    saved_owners,
                    open_sqlite=self._open_sqlite,
                )
                conn = self._open_sqlite(db_path, create_schema=True)
            except Exception:
                self._block_writes("legacy JSON database migration failed")
                logger.exception(
                    "Failed to migrate legacy database %s to SQLite %s; "
                    "blocking writes to prevent data loss",
                    legacy_json,
                    db_path,
                )
                return

            saved_cells = {
                cell_key: self._cell_digest(blob)
                for cell_key, blob in raw_cells.items()
            }
            self._archive_migrated_json(legacy_json)
            self._conn = conn
            self._wal_chmodded = True
            self._clear_write_block()
            self._update_from_read(parsed)
            self._saved_cells = saved_cells
            self._saved_owners = saved_owners
            self._dirty_keys.clear()
            self._full_sync_needed = False
            self._last_saved_data = True
            logger.info(
                "Migrated legacy JSON database %s to SQLite %s", legacy_json, db_path
            )
            return

        # Case C: Brand-new install (neither .db nor legacy .json exists)
        logger.debug("Database file not found, creating new one...")
        self._clear_write_block()
        self._saved_cells = {}
        self._saved_owners = set()
        self._dirty_keys.clear()
        self._full_sync_needed = False

    def _update_from_read(
        self,
        items: dict,
        *,
        secret_scan_data: dict | None = None,
    ) -> None:
        """Update DB from persisted storage without write-protection checks."""
        if secret_scan_data is None:
            register_secrets(items)
        elif secret_scan_data:
            register_secrets(secret_scan_data)
        super().update(items)
        self._last_saved_data = None
        self._full_sync_needed = True

    def process_db_autofix(self, db: dict) -> bool:
        if not isinstance(db, dict) or not utils.is_serializable(db):
            return False

        for key, value in db.copy().items():
            if not isinstance(key, (str, int)) or isinstance(key, bool):
                del db[key]
                logger.warning(
                    "DbAutoFix: Dropped key %s, because it is not string or int",
                    key,
                )
                continue

            if not isinstance(value, dict):
                # If value is not a dict (module values), drop it,
                # otherwise it may cause problems
                del db[key]
                logger.warning(
                    "DbAutoFix: Dropped key %s, because it is non-dict, but %s",
                    key,
                    type(value),
                )
                continue

            for subkey in list(value):
                if not isinstance(subkey, (str, int)) or isinstance(subkey, bool):
                    del db[key][subkey]
                    logger.warning(
                        (
                            "DbAutoFix: Dropped subkey %s of db key %s, because it is"
                            " not string or int"
                        ),
                        subkey,
                        key,
                    )
                    continue

        return True

    @staticmethod
    def _normalize_db_key_str(key: typing.Any) -> str:
        if type(key) is str:
            return key
        if isinstance(key, str):
            return str.__str__(key)
        if isinstance(key, int) and not isinstance(key, bool):
            return str(int(key))
        raise TypeError(f"Unsupported database key type: {type(key).__name__}")

    def _serialize_db_cells(
        self,
    ) -> tuple[dict[tuple[str, str], bytes], set[str]]:
        cells: dict[tuple[str, str], bytes] = {}
        owners: set[str] = set()
        for owner, section in self.items():
            owner_str = self._normalize_db_key_str(owner)
            if not isinstance(section, dict):
                raise TypeError(
                    f"Unsupported section value type for {owner!r}: {type(section).__name__}"
                )
            if owner_str in owners:
                raise sqlite3.IntegrityError("Ambiguous numeric database owner")
            owners.add(owner_str)
            for key, value in section.items():
                key_str = self._normalize_db_key_str(key)
                if (owner_str, key_str) in cells:
                    raise sqlite3.IntegrityError("Ambiguous numeric database key")
                cells[(owner_str, key_str)] = orjson.dumps(
                    value, option=orjson.OPT_NON_STR_KEYS
                )
        return cells, owners

    def _serialize_db_cells_skipping_collisions(
        self,
    ) -> tuple[
        dict[tuple[str, str], bytes],
        set[str],
        set[str],
        set[tuple[str, str]],
    ]:
        """Serialize all non-colliding owners/keys while reporting colliding ones."""
        owner_groups: dict[str, list[dict]] = {}
        for owner, section in self.items():
            owner_str = self._normalize_db_key_str(owner)
            if not isinstance(section, dict):
                raise TypeError(
                    f"Unsupported section value type for {owner!r}: {type(section).__name__}"
                )
            owner_groups.setdefault(owner_str, []).append(section)

        cells: dict[tuple[str, str], bytes] = {}
        owners: set[str] = set()
        colliding_owners: set[str] = set()
        colliding_cells: set[tuple[str, str]] = set()

        for owner_str, sections in owner_groups.items():
            if len(sections) > 1:
                colliding_owners.add(owner_str)
                continue

            owners.add(owner_str)
            section = sections[0]
            seen_keys: dict[str, list[typing.Any]] = {}
            for key, value in section.items():
                key_str = self._normalize_db_key_str(key)
                seen_keys.setdefault(key_str, []).append(value)

            for key_str, values in seen_keys.items():
                cell_key = (owner_str, key_str)
                if len(values) > 1:
                    colliding_cells.add(cell_key)
                    continue
                cells[cell_key] = orjson.dumps(
                    values[0], option=orjson.OPT_NON_STR_KEYS
                )

        return cells, owners, colliding_owners, colliding_cells

    def _replace_sqlite_atomically(
        self,
        db_path: Path,
        current_cells: dict[tuple[str, str], bytes],
        current_owners: set[str],
    ) -> None:
        """Atomically replace db_path with a fresh SQLite WAL DB and reopen self._conn."""
        with self._get_sqlite_lock():
            self.close()
            self._write_sqlite_cells_atomic(
                db_path,
                current_cells,
                current_owners,
                open_sqlite=self._open_sqlite,
            )
            try:
                self._conn = self._open_sqlite(db_path, create_schema=True)
                self._wal_chmodded = True
            except Exception:
                logger.warning(
                    "Database replaced atomically at %s, but eager reopen failed; "
                    "will reopen lazily on next save",
                    db_path,
                    exc_info=True,
                )
                self._conn = None
                self._wal_chmodded = False

    def _save_sqlite_full(
        self,
        db_path: Path,
        *,
        force: bool = False,
        atomic_replace: bool = False,
    ) -> bool:
        with self._get_sqlite_lock():
            had_collisions = False
            colliding_owners: set[str] = set()
            colliding_cells: set[tuple[str, str]] = set()
            try:
                current_cells, current_owners = self._serialize_db_cells()
            except sqlite3.IntegrityError:
                if force or atomic_replace or self._replace_corrupt_on_save:
                    logger.exception("Refusing to overwrite colliding database keys")
                    return False
                had_collisions = True
                logger.exception(
                    "Refusing to overwrite colliding database keys; "
                    "saving remaining non-colliding sections"
                )
                try:
                    (
                        current_cells,
                        current_owners,
                        colliding_owners,
                        colliding_cells,
                    ) = self._serialize_db_cells_skipping_collisions()
                except (TypeError, ValueError):
                    if not self.process_db_autofix(self):
                        self._restore_revision()
                    try:
                        (
                            current_cells,
                            current_owners,
                            colliding_owners,
                            colliding_cells,
                        ) = self._serialize_db_cells_skipping_collisions()
                    except (TypeError, ValueError):
                        self._restore_revision()
            except (TypeError, ValueError):
                if not self.process_db_autofix(self):
                    self._restore_revision()

                try:
                    current_cells, current_owners = self._serialize_db_cells()
                except sqlite3.IntegrityError:
                    if force or atomic_replace or self._replace_corrupt_on_save:
                        logger.exception("Refusing to overwrite colliding database keys")
                        return False
                    had_collisions = True
                    logger.exception(
                        "Refusing to overwrite colliding database keys; "
                        "saving remaining non-colliding sections"
                    )
                    try:
                        (
                            current_cells,
                            current_owners,
                            colliding_owners,
                            colliding_cells,
                        ) = self._serialize_db_cells_skipping_collisions()
                    except (TypeError, ValueError):
                        self._restore_revision()
                except (TypeError, ValueError):
                    self._restore_revision()

            current_digests = {
                cell_key: self._cell_digest(blob)
                for cell_key, blob in current_cells.items()
            }

            def _finish_save() -> bool:
                if had_collisions:
                    preserved_cells = {
                        cell_key: digest
                        for cell_key, digest in self._saved_cells.items()
                        if cell_key in colliding_cells
                        or cell_key[0] in colliding_owners
                    }
                    preserved_cells.update(current_digests)
                    self._saved_cells = preserved_cells
                    self._saved_owners = current_owners | (
                        self._saved_owners & colliding_owners
                    )
                    self._dirty_keys.intersection_update(
                        {
                            cell_key
                            for cell_key in self._dirty_keys
                            if cell_key[0] in colliding_owners
                            or cell_key in colliding_cells
                        }
                    )
                    self._full_sync_needed = True
                else:
                    self._saved_cells = current_digests
                    self._saved_owners = current_owners
                    self._dirty_keys.clear()
                    self._full_sync_needed = False
                self._last_saved_data = True
                self._cancel_save_handle()
                self._save_scheduled = False
                return not had_collisions

            if atomic_replace or self._replace_corrupt_on_save:
                try:
                    self._replace_sqlite_atomically(
                        db_path, current_cells, current_owners
                    )
                except Exception:
                    logger.exception("Database save failed!")
                    return False
                self._replace_corrupt_on_save = False
                return _finish_save()

            if force:
                to_upsert = [
                    (owner, key, blob)
                    for (owner, key), blob in current_cells.items()
                ]
                to_delete: list[tuple[str, str]] = []
                owners_to_add = [(owner,) for owner in sorted(current_owners)]
                owners_to_delete: list[tuple[str]] = []
            else:
                to_upsert = [
                    (owner, key, blob)
                    for (owner, key), blob in current_cells.items()
                    if self._saved_cells.get((owner, key))
                    != current_digests[(owner, key)]
                ]
                to_delete = [
                    cell_key
                    for cell_key in self._saved_cells
                    if cell_key not in current_digests
                    and cell_key not in colliding_cells
                    and cell_key[0] not in colliding_owners
                ]
                owners_to_add = [
                    (owner,)
                    for owner in sorted(current_owners - self._saved_owners)
                ]
                owners_to_delete = [
                    (owner,)
                    for owner in sorted(
                        self._saved_owners - current_owners - colliding_owners
                    )
                ]
                if (
                    not to_upsert
                    and not to_delete
                    and not owners_to_add
                    and not owners_to_delete
                ):
                    return _finish_save()

            conn = None
            try:
                conn = self._ensure_conn()
                conn.execute("BEGIN IMMEDIATE")
                if force:
                    conn.execute("DELETE FROM kv")
                    conn.execute("DELETE FROM owners")
                else:
                    if to_delete:
                        conn.executemany(
                            "DELETE FROM kv WHERE owner = ? AND key = ?",
                            to_delete,
                        )
                    if owners_to_delete:
                        conn.executemany(
                            "DELETE FROM owners WHERE owner = ?",
                            owners_to_delete,
                        )
                if owners_to_add:
                    conn.executemany(
                        "INSERT OR IGNORE INTO owners (owner) VALUES (?)",
                        owners_to_add,
                    )
                if to_upsert:
                    conn.executemany(
                        "INSERT OR REPLACE INTO kv (owner, key, value) VALUES (?, ?, ?)",
                        to_upsert,
                    )
                conn.execute("COMMIT")
                if not self._wal_chmodded:
                    self._chmod_sqlite_files(db_path)
                    self._wal_chmodded = True
            except BaseException as exc:
                self._abort_transaction(conn)
                if not isinstance(exc, Exception):
                    raise
                logger.exception("Database save failed!")
                return False

            return _finish_save()

    def save(self, *, force: bool = False, _incremental: bool = False) -> bool:
        """Save changed database content, including direct edits to nested values."""
        if self._writes_blocked:
            self._warn_writes_blocked()
            return False

        if self._redis:
            try:
                data = orjson.dumps(self, option=orjson.OPT_NON_STR_KEYS)
            except (TypeError, ValueError):
                if not self.process_db_autofix(self):
                    self._restore_revision()

                try:
                    data = orjson.dumps(self, option=orjson.OPT_NON_STR_KEYS)
                except (TypeError, ValueError):
                    self._restore_revision()

            if self._next_revision_call < time.time():
                self._revisions += [data]
                self._next_revision_call = time.time() + 3

            while len(self._revisions) > 2:
                self._revisions.pop(0)

            self._redis_dirty = True
            self._redis_save_seq += 1
            if not self._has_active_saving_task():
                self._saving_task = None
                try:
                    loop = asyncio.get_running_loop()
                except RuntimeError:
                    try:
                        payload = json.dumps(self, ensure_ascii=True)
                        self._redis_save_sync(payload, self._redis_save_seq)
                    except Exception:
                        logger.exception("Database Redis save failed!")
                        return False
                    self._redis_dirty = False
                else:
                    self._saving_task = loop.create_task(self._redis_save())
            return True

        with self._get_sqlite_lock():
            if self._writes_blocked:
                self._warn_writes_blocked()
                return False

            db_path = Path(self._db_file)
            bad_symlink = self._has_symlink_path_or_sidecar(db_path)
            if bad_symlink is not None:
                logger.error("Refusing to save database through symlink %s", bad_symlink)
                return False

            recreate_atomically = self._replace_corrupt_on_save
            if not db_path.exists():
                self.close()
                force = True
                recreate_atomically = True

            if self._last_saved_data is None:
                force = True

            if (
                _incremental
                and not force
                and not self._full_sync_needed
                and not recreate_atomically
                and self._dirty_keys
            ):
                dirty = list(self._dirty_keys)
                to_upsert: list[tuple[str, str, bytes]] = []
                upsert_digests: list[tuple[str, str, bytes]] = []
                to_delete: list[tuple[str, str]] = []
                new_owners: list[tuple[str]] = []
                seen_new_owners: set[str] = set()
                try:
                    for owner, key in dirty:
                        section = dict.get(self, owner)
                        if isinstance(section, dict) and key in section:
                            blob = orjson.dumps(
                                section[key], option=orjson.OPT_NON_STR_KEYS
                            )
                            digest = self._cell_digest(blob)
                            if (
                                owner not in self._saved_owners
                                and owner not in seen_new_owners
                            ):
                                new_owners.append((owner,))
                                seen_new_owners.add(owner)
                            if self._saved_cells.get((owner, key)) != digest:
                                to_upsert.append((owner, key, blob))
                                upsert_digests.append((owner, key, digest))
                        elif (owner, key) in self._saved_cells:
                            to_delete.append((owner, key))
                except (TypeError, ValueError):
                    return self._save_sqlite_full(
                        db_path, force=force, atomic_replace=recreate_atomically
                    )

                if new_owners or to_upsert or to_delete:
                    conn = None
                    try:
                        conn = self._ensure_conn()
                        conn.execute("BEGIN IMMEDIATE")
                        if new_owners:
                            conn.executemany(
                                "INSERT OR IGNORE INTO owners (owner) VALUES (?)",
                                new_owners,
                            )
                        if to_delete:
                            conn.executemany(
                                "DELETE FROM kv WHERE owner = ? AND key = ?",
                                to_delete,
                            )
                        if to_upsert:
                            conn.executemany(
                                "INSERT OR REPLACE INTO kv (owner, key, value) VALUES (?, ?, ?)",
                                to_upsert,
                            )
                        conn.execute("COMMIT")
                        if not self._wal_chmodded:
                            self._chmod_sqlite_files(db_path)
                            self._wal_chmodded = True
                    except BaseException as exc:
                        self._abort_transaction(conn)
                        if not isinstance(exc, Exception):
                            raise
                        logger.exception("Database save failed!")
                        return False

                    self._saved_owners.update(seen_new_owners)
                    for owner, key in to_delete:
                        self._saved_cells.pop((owner, key), None)
                    for owner, key, digest in upsert_digests:
                        self._saved_cells[(owner, key)] = digest

                self._dirty_keys.difference_update(dirty)
                self._last_saved_data = True
                self._cancel_save_handle()
                self._save_scheduled = False
                return True

            return self._save_sqlite_full(
                db_path, force=force, atomic_replace=recreate_atomically
            )

    def _restore_revision(self) -> typing.NoReturn:
        """Restore the last healthy revision of the database"""
        rev = None
        if self._revisions:
            try:
                candidate = json.loads(self._revisions.pop())
                while not self.process_db_autofix(candidate):
                    candidate = json.loads(self._revisions.pop())
                rev = candidate
            except IndexError:
                rev = None

        rebuilt_cells: dict[tuple[str, str], bytes] | None = None
        rebuilt_owners: set[str] | None = None
        if (
            rev is None
            and not self._redis
            and not self._replace_corrupt_on_save
            and (
                self._saved_cells
                or self._saved_owners
                or self._last_saved_data is not None
            )
        ):
            db_file = getattr(self, "_db_file", None)
            db_path = Path(db_file) if db_file is not None else None
            if (
                db_path is not None
                and self._has_symlink_path_or_sidecar(db_path) is None
            ):
                rebuilt: dict[str, dict[str, typing.Any]] | None = None
                loaded_cells: dict[tuple[str, str], bytes] = {}
                loaded_owners: set[str] = set()
                conn = None
                try:
                    with self._get_sqlite_lock():
                        st = os.stat(db_path)
                        if not stat.S_ISREG(st.st_mode) or st.st_size <= 0:
                            raise OSError(
                                f"Database path is not a non-empty regular file: {db_path}"
                            )
                        with open(db_path, "rb") as handle:
                            header = handle.read(16)
                        if header != b"SQLite format 3\x00":
                            raise ValueError(
                                f"Database file is not a valid SQLite database: {db_path}"
                            )
                        conn = self._open_sqlite(db_path, create_schema=False)
                        table = conn.execute(
                            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='kv'"
                        ).fetchone()
                        if table is None:
                            raise ValueError(
                                "SQLite database is missing required 'kv' table"
                            )
                        parsed: dict[str, dict[str, typing.Any]] = {}
                        has_owners_table = (
                            conn.execute(
                                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='owners'"
                            ).fetchone()
                            is not None
                        )
                        if has_owners_table:
                            for (owner,) in conn.execute(
                                "SELECT owner FROM owners"
                            ).fetchall():
                                if not isinstance(owner, str):
                                    raise ValueError(
                                        f"Invalid SQLite owner key type: {type(owner).__name__}"
                                    )
                                parsed.setdefault(owner, {})
                                loaded_owners.add(owner)
                        for owner, key, raw_value in conn.execute(
                            "SELECT owner, key, value FROM kv"
                        ).fetchall():
                            if not isinstance(owner, str) or not isinstance(key, str):
                                raise ValueError(
                                    "Invalid SQLite kv key types: "
                                    f"{type(owner).__name__}, {type(key).__name__}"
                                )
                            if isinstance(raw_value, memoryview):
                                raw_bytes = raw_value.tobytes()
                            elif isinstance(raw_value, (bytes, bytearray)):
                                raw_bytes = bytes(raw_value)
                            elif isinstance(raw_value, str):
                                raw_bytes = raw_value.encode("utf-8")
                            else:
                                raise ValueError(
                                    f"Invalid SQLite kv value type: {type(raw_value).__name__}"
                                )
                            parsed.setdefault(owner, {})[key] = orjson.loads(
                                raw_bytes
                            )
                            loaded_cells[(owner, key)] = self._cell_digest(raw_bytes)
                            loaded_owners.add(owner)
                        if not self._validate_db_schema(parsed):
                            raise ValueError("Invalid SQLite database schema")
                        rebuilt = parsed
                except Exception:
                    rebuilt = None
                finally:
                    if conn is not None:
                        with contextlib.suppress(Exception):
                            conn.close()
                if rebuilt is not None and self.process_db_autofix(rebuilt):
                    rev = rebuilt
                    rebuilt_cells = loaded_cells
                    rebuilt_owners = loaded_owners

        if rev is None:
            raise RuntimeError(
                "Can't find revision to restore broken database from "
                "database is most likely broken and will lead to problems, "
                "so its save is forbidden."
            )

        super().clear()
        super().update(rev)
        if rebuilt_cells is not None and rebuilt_owners is not None:
            self._saved_cells = rebuilt_cells
            self._saved_owners = rebuilt_owners
        self._dirty_keys.clear()
        self._full_sync_needed = bool(self._redis)

        raise RuntimeError(
            "Rewriting database to the last revision because new one destructed it"
        )

    def _schedule_save(self) -> bool:
        """
        Debounced database save. Coalesces rapid writes (e.g. the config
        autosaver storm) into a single flush instead of serializing the
        whole database on every set
        """
        if self._writes_blocked:
            self._warn_writes_blocked()
            return False

        try:
            loop = asyncio.get_running_loop()
        except RuntimeError:
            return self.save(_incremental=True)

        if not self._save_scheduled:
            self._save_scheduled = True
            self._save_handle = loop.call_later(0.5, self._flush)

        return True

    def _flush(self):
        self._save_scheduled = False
        self._cancel_save_handle()
        if self._writes_blocked:
            return
        try:
            self.save(_incremental=True)
        except Exception:
            logger.exception("Deferred database save failed")

    def _flush_pending(self) -> None:
        """Flush debounced and direct nested changes before restart or shutdown."""
        self._cancel_save_handle()

        if self._writes_blocked:
            self._save_scheduled = False
            self._cancel_saving_task()
            self.close()
            return

        if not self._redis:
            with self._get_sqlite_lock():
                if self._writes_blocked:
                    self._save_scheduled = False
                    self.close()
                    return
                if self._save_scheduled or hasattr(self, "_db_file"):
                    self._full_sync_needed = True
                    self._flush()
                self.close()
            return

        if self._save_scheduled:
            self._save_scheduled = False
            self._redis_dirty = True

        task = self._saving_task
        has_pending_task = task is not None and not (
            callable(getattr(task, "done", None)) and task.done()
        )
        if self._redis_dirty or has_pending_task:
            self._cancel_saving_task()
            self._redis_save_seq += 1
            seq = self._redis_save_seq
            try:
                payload = json.dumps(self, ensure_ascii=True)
                self._redis_save_sync(payload, seq)
            except Exception:
                logger.exception("Failed to flush database to Redis on shutdown")
            else:
                self._redis_dirty = False

    async def store_asset(self, message: Message) -> int:
        """
        Save assets
        returns asset_id as integer
        """

        try:
            _assets_topic_id = self.get("heroku.forums", "forums_cache", {})[
                CONTENT_CHANNEL_TITLE
            ]["Assets"]
        except (TypeError, KeyError):
            raise NoAssetsChannel("Tried to save asset to non-existing asset topic.")

        if not (_content_channel_id := self.get("heroku.forums", "channel_id", None)):
            raise NoContentChannel(
                "Tried to save asset with non-existing content channel."
            )

        return (
            (
                await self._client.send_message(
                    _content_channel_id, message, reply_to=_assets_topic_id
                )
            ).id
            if isinstance(message, Message)
            else (
                await self._client.send_message(
                    _content_channel_id,
                    file=message,
                    force_document=True,
                    message_thread_id=_assets_topic_id,
                )
            ).id
        )

    async def fetch_asset(self, asset_id: int) -> Message | None:
        """Fetch previously saved asset by its asset_id"""

        if not (_content_channel_id := self.get("heroku.forums", "channel_id", None)):
            raise NoContentChannel(
                "Tried to save asset with non-existing content channel."
            )

        try:
            _assets_topic_id = self.get("heroku.forums", "forums_cache", {})[
                CONTENT_CHANNEL_TITLE
            ]["Assets"]
        except (TypeError, KeyError):
            raise NoAssetsChannel("Tried to save asset to non-existing asset topic.")

        asset = await self._client.get_messages(
            _content_channel_id, reply_to=_assets_topic_id, ids=[asset_id]
        )

        return asset[0] if asset else None

    _IMMUTABLE_TYPES = frozenset({str, int, float, bool, type(None)})

    @classmethod
    def _copy_value(cls, value):
        vtype = type(value)
        imm = cls._IMMUTABLE_TYPES
        if vtype in imm:
            return value
        if vtype is list:
            return [
                item if type(item) in imm else cls._copy_value(item)
                for item in value
            ]
        if vtype is dict:
            return {
                k: v if type(v) in imm else cls._copy_value(v)
                for k, v in value.items()
            }
        return copy.deepcopy(value)

    def get(
        self,
        owner: str,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable:
        """Get database key snapshot"""
        try:
            value = self[owner][key]
        except KeyError:
            value = default
        vtype = type(value)
        if vtype in self._IMMUTABLE_TYPES:
            return value
        try:
            return self._copy_value(value)
        except RecursionError:
            return copy.deepcopy(value)

    def _get_raw(
        self,
        owner: str,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable:
        """Get database key"""
        try:
            return self[owner][key]
        except KeyError:
            return default

    def get_nocopy(
        self,
        owner: str,
        key: str,
        default: JSONSerializable | None = None,
    ) -> JSONSerializable:
        """Get database key without copying.

        Read-only fast path for internal hot lookups: returns the stored
        object as-is instead of a deepcopy, so the caller must never
        mutate the result.
        """
        return self._get_raw(owner, key, default)

    @staticmethod
    def _check_numeric_key(mapping, key):
        # JSON and SQLite store both integer keys and their decimal strings
        # as text. Do not let a second spelling silently replace a live key.
        if isinstance(key, int) and not isinstance(key, bool):
            conflict = str(int(key)) in mapping
        elif isinstance(key, str):
            key_str = key if type(key) is str else str.__str__(key)
            if not key_str or key_str[0] not in "-0123456789":
                return
            try:
                number = int(key_str)
            except ValueError:
                return
            conflict = str(number) == key_str and number in mapping
            if conflict:
                conflict = any(
                    k == number and isinstance(k, int) and not isinstance(k, bool)
                    for k in mapping
                )
        else:
            return
        if conflict:
            raise ValueError("Conflicting integer and string database keys")

    def set(self, owner: str, key: str, value: JSONSerializable) -> bool:
        """Set database key"""
        if type(owner) is not str and not utils.is_serializable(owner):
            raise RuntimeError(
                "Attempted to write object to "
                f"{owner=} ({type(owner)=}) of database. It is not "
                "JSON-serializable key which will cause errors"
            )

        if type(key) is not str and not utils.is_serializable(key):
            raise RuntimeError(
                "Attempted to write object to "
                f"{key=} ({type(key)=}) of database. It is not "
                "JSON-serializable key which will cause errors"
            )

        if type(value) not in self._IMMUTABLE_TYPES and not utils.is_serializable(value):
            raise RuntimeError(
                "Attempted to write object of "
                f"{key=} ({type(value)=}) to database. It is not "
                "JSON-serializable value which will cause errors"
            )

        with self._get_sqlite_lock():
            self._check_numeric_key(self, owner)
            self._check_numeric_key(dict.get(self, owner, ()), key)
            super().setdefault(owner, {})[key] = value
            if type(owner) is str and type(key) is str:
                self._dirty_keys.add((owner, key))
            else:
                self._full_sync_needed = True
        register_secret_if_named(key, value)
        return self._schedule_save()

    def __setitem__(self, owner: str, value: JSONSerializable) -> None:
        if not utils.is_serializable(owner):
            raise RuntimeError(
                "Attempted to write object to "
                f"{owner=} ({type(owner)=}) of database. It is not "
                "JSON-serializable key which will cause errors"
            )

        if not utils.is_serializable(value):
            raise RuntimeError(
                "Attempted to write object of "
                f"{owner=} ({type(value)=}) to database. It is not "
                "JSON-serializable value which will cause errors"
            )

        super().__setitem__(owner, value)
        self._full_sync_needed = True

    def __delitem__(self, owner: str) -> None:
        super().__delitem__(owner)
        self._full_sync_needed = True

    def pop(self, *args):
        result = super().pop(*args)
        self._full_sync_needed = True
        return result

    def popitem(self):
        result = super().popitem()
        self._full_sync_needed = True
        return result

    def clear(self) -> None:
        super().clear()
        self._dirty_keys.clear()
        self._full_sync_needed = True
        self._content_channel_cache = None

    def update(self, *args, **kwargs) -> None:
        items = dict(*args, **kwargs)
        super().update(items)
        self._full_sync_needed = True

    def __ior__(self, other):
        result = super().__ior__(other)
        self._full_sync_needed = True
        return result

    def setdefault(self, owner, default=None):
        self._full_sync_needed = True
        return super().setdefault(owner, default)

    def pointer(
        self,
        owner: str,
        key: str,
        default: JSONSerializable | None = None,
        item_type: typing.Any | None = None,
    ) -> JSONSerializable | PointerList | PointerDict:
        """Get a pointer to database key"""
        value = self._get_raw(owner, key, default)
        mapping = {
            list: PointerList,
            dict: PointerDict,
            collections.abc.Hashable: lambda v: v,
        }

        pointer_constructor = next(
            (pointer for type_, pointer in mapping.items() if isinstance(value, type_)),
            None,
        )

        if (current_value := self._get_raw(owner, key, None)) and type(
            current_value
        ) is not type(default):
            raise ValueError(
                f"Can't switch the type of pointer in database (current: {type(current_value)}, requested: {type(default)})"
            )

        if pointer_constructor is None:
            raise ValueError(
                f"Pointer for type {type(value).__name__} is not implemented"
            )

        if item_type is not None:
            if isinstance(value, list):
                for item in self._get_raw(owner, key, default):
                    if not isinstance(item, dict):
                        raise ValueError(
                            "Item type can only be specified for dedicated keys and"
                            " can't be mixed with other ones"
                        )

                return NamedTupleMiddlewareList(
                    pointer_constructor(self, owner, key, default),
                    item_type,
                )
            if isinstance(value, dict):
                for item in self._get_raw(owner, key, default).values():
                    if not isinstance(item, dict):
                        raise ValueError(
                            "Item type can only be specified for dedicated keys and"
                            " can't be mixed with other ones"
                        )

                return NamedTupleMiddlewareDict(
                    pointer_constructor(self, owner, key, default),
                    item_type,
                )

        return pointer_constructor(self, owner, key, default)
