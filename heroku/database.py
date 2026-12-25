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
import json
import logging
import os
import re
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
from herokutl.tl.types import Message, User

from . import main, utils
from ._internal import (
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
    def __init__(self, client: CustomTelegramClient):
        super().__init__()
        self._client: CustomTelegramClient = client
        self._next_revision_call: int = 0
        self._revisions: list[bytes] = []
        self._save_scheduled: bool = False
        self._save_handle: asyncio.Handle | None = None
        self._last_saved_data: bytes | str | None = None
        self._me: User = None
        self._redis: typing.Any = None
        self._saving_task: asyncio.Future = None
        self._writes_blocked: bool = False
        self._write_block_warned: bool = False
        self._redis_dirty: bool = False
        self._redis_save_seq: int = 0
        self._redis_written_seq: int = 0
        self._redis_write_lock = threading.Lock()

        register_exit_flusher(self._flush_pending)

    def __repr__(self):
        return object.__repr__(self)

    def unblock_writes(self) -> None:
        """Lift write protection after an explicit recovery/restore operation."""
        self._writes_blocked = False
        self._write_block_warned = False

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

    def _backup_corrupt_file(self) -> Path | None:
        """Preserve a corrupt local DB file as a 0o600 sibling .corrupt-* copy."""
        db_file = getattr(self, "_db_file", None)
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

        if hasattr(os, "O_DIRECTORY"):
            with contextlib.suppress(OSError):
                directory = os.open(backup_path.parent, os.O_DIRECTORY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)

        return backup_path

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

        self._db_file = main.BASE_PATH / f"config-{self._client.tg_id}.json"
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

    async def ensure_content_channel(self):
        content_channel = None
        existing_channel_id = self.get("heroku.forums", "channel_id", None)
        titled_channel = None

        async for dialog in self._client.iter_dialogs():
            dialog_id = getattr(dialog.entity, "id", None)
            dialog_title = (dialog.title or "").lower()
            if existing_channel_id and dialog_id == existing_channel_id:
                if not await utils.is_private_asset_channel(
                    self._client, dialog.entity, allow_participants=True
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
                    existing_channel_id,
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
                self._writes_blocked = True
                self._write_block_warned = False
                logger.exception(
                    "Error reading redis database; blocking writes to prevent data loss"
                )
                return

            if raw is None:
                logger.debug(
                    "Redis database key not found for %s, starting with empty database",
                    self._client.tg_id,
                )
                self._writes_blocked = False
                self._write_block_warned = False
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
                self._writes_blocked = True
                self._write_block_warned = False
                logger.exception(
                    "Error decoding redis database; blocking writes to prevent data loss"
                )
                return

            if not self._validate_db_schema(parsed):
                self._writes_blocked = True
                self._write_block_warned = False
                logger.error(
                    "Redis database schema is invalid; blocking writes to prevent data loss"
                )
                return

            self._writes_blocked = False
            self._write_block_warned = False
            self._update_from_read(parsed)
            return

        try:
            db = self._db_file.read_text(encoding="utf-8")
            if re.search(r'"(hikka\.)(\S+\":)', db):
                logging.warning("Converting db after update")
                db = re.sub(r"(hikka\.)(\S+\":)", lambda m: "heroku." + m.group(2), db)
            if re.search(r'"(legacy\.)(\S+\":)', db):
                logging.warning("Converting db after update")
                db = re.sub(r"(legacy\.)(\S+\":)", lambda m: "heroku." + m.group(2), db)
            parsed = json.loads(db)
        except FileNotFoundError:
            logger.debug("Database file not found, creating new one...")
            self._writes_blocked = False
            self._write_block_warned = False
            return
        except (
            json.decoder.JSONDecodeError,
            UnicodeDecodeError,
            OSError,
            RecursionError,
        ) as exc:
            backup = None if isinstance(exc, OSError) else self._backup_corrupt_file()
            self._writes_blocked = True
            self._write_block_warned = False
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
            backup = self._backup_corrupt_file()
            self._writes_blocked = True
            self._write_block_warned = False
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

        self._writes_blocked = False
        self._write_block_warned = False
        self._update_from_read(parsed)

    def _update_from_read(self, items: dict) -> None:
        """Update DB from persisted storage without write-protection checks."""
        register_secrets(items)
        super().update(items)
        self._last_saved_data = None

    def process_db_autofix(self, db: dict) -> bool:
        if not isinstance(db, dict) or not utils.is_serializable(db):
            return False

        for key, value in db.copy().items():
            if not isinstance(key, (str, int)):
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
                if not isinstance(subkey, (str, int)):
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

    def save(self) -> bool:
        """Save changed database content, including direct edits to nested values."""
        if self._writes_blocked:
            self._warn_writes_blocked()
            return False

        try:
            # orjson is ~8x faster than stdlib json on large snapshots and
            # stringifies non-str keys the same way (OPT_NON_STR_KEYS).
            # It is also strictly wider on input: values stdlib tolerates but
            # cannot express (NaN/Infinity) become null; types stdlib rejects
            # (datetime, uuid, dataclass) are serialized natively instead of
            # triggering an autofix restore.
            data = orjson.dumps(self, option=orjson.OPT_NON_STR_KEYS)
        except (TypeError, ValueError):
            if not self.process_db_autofix(self):
                self._restore_revision()

            try:
                data = orjson.dumps(self, option=orjson.OPT_NON_STR_KEYS)
            except (TypeError, ValueError):
                self._restore_revision()

        # Keep serializing here for modules which mutate nested dicts directly,
        # but avoid rewriting and fsyncing the same snapshot every three seconds.
        # Redis retains its existing delayed-save behavior.
        if not self._redis and data == self._last_saved_data:
            return True

        if self._next_revision_call < time.time():
            self._revisions += [data]
            self._next_revision_call = time.time() + 3

        # Two full snapshots (~2×14 MB on a big account) are enough to
        # recover from one broken revision; the previous five kept
        # ~70 MB of history alive for no realistic benefit
        while len(self._revisions) > 2:
            self._revisions.pop(0)

        if self._redis:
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

        try:
            main._atomic_write_text(self._db_file, data)
        except Exception:
            logger.exception("Database save failed!")
            return False

        self._last_saved_data = data
        return True

    def _restore_revision(self) -> typing.NoReturn:
        """Restore the last healthy revision of the database"""
        try:
            rev = json.loads(self._revisions.pop())
            while not self.process_db_autofix(rev):
                rev = json.loads(self._revisions.pop())
        except IndexError:
            raise RuntimeError(
                "Can't find revision to restore broken database from "
                "database is most likely broken and will lead to problems, "
                "so its save is forbidden."
            )

        self.clear()
        self.update(**rev)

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
            return self.save()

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
            self.save()
        except Exception:
            logger.exception("Deferred database save failed")

    def _flush_pending(self) -> None:
        """Flush debounced and direct nested changes before restart or shutdown."""
        self._cancel_save_handle()

        if self._writes_blocked:
            self._save_scheduled = False
            self._cancel_saving_task()
            return

        if not self._redis:
            if self._save_scheduled or hasattr(self, "_db_file"):
                self._flush()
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

        super().setdefault(owner, {})[key] = value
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

    def update(self, *args, **kwargs) -> None:
        items = dict(*args, **kwargs)
        return super().update(items)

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
