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
import contextlib
import copy
import datetime
import html
import inspect
import io
import logging
import math
import os
import re
import time
import zipfile
import orjson

from pathlib import Path, PurePosixPath

from herokutl.tl.types import Message, PeerChannel

from .. import loader, main, utils
from ..inline.types import BotInlineCall

logger = logging.getLogger(__name__)


@loader.tds
class HerokuBackupMod(loader.Module):
    """Handles database and modules backups"""

    strings = {"name": "RatkoBackup"}
    _error_backoff = 300

    def __init__(self):
        self._schedule_changed = asyncio.Event()

    def _notify_schedule_changed(self, *, start_loop: bool = False) -> None:
        self._schedule_changed.set()
        if not start_loop:
            return
        handler = getattr(self, "handler", None)
        if handler is not None and not getattr(handler, "status", False):
            start = getattr(handler, "start", None)
            if callable(start):
                start()

    async def _wait_backoff(self, timeout: float | None = None) -> None:
        delay = self._error_backoff if timeout is None else timeout
        if self._schedule_changed.is_set():
            return
        with contextlib.suppress(asyncio.TimeoutError):
            await asyncio.wait_for(self._schedule_changed.wait(), timeout=delay)

    def _get_loaded_modules_map(self) -> dict:
        loader_mod = self.lookup("LoaderMod") if hasattr(self, "lookup") else None
        if loader_mod and hasattr(loader_mod, "get"):
            return loader_mod.get("loaded_modules", {})
        return self._db.get("LoaderMod", "loaded_modules", {})

    def _build_mods_zip(self) -> tuple[bytes, int]:
        loaded_modules = self._get_loaded_modules_map()
        suffix = f"_{self.tg_id}.py"
        module_names = (
            set(loaded_modules.keys()) if isinstance(loaded_modules, dict) else set()
        )

        mods = io.BytesIO()
        with zipfile.ZipFile(mods, "w", zipfile.ZIP_DEFLATED) as zipf:
            if os.path.isdir(loader.LOADED_MODULES_DIR):
                with os.scandir(loader.LOADED_MODULES_DIR) as entries:
                    for entry in sorted(entries, key=lambda item: item.name):
                        if (
                            entry.is_file(follow_symlinks=False)
                            and not entry.name.startswith("_")
                            and entry.name.endswith(suffix)
                        ):
                            with open(entry.path, "rb") as f:
                                zipf.writestr(entry.name, f.read())
                            module_names.add(entry.name[: -len(suffix)])

            zipf.writestr(
                "db_mods.json",
                orjson.dumps(
                    loaded_modules,
                    option=orjson.OPT_INDENT_2 | orjson.OPT_NON_STR_KEYS,
                ),
            )

        return mods.getvalue(), len(module_names)

    @staticmethod
    def _normalize_zip_path(raw_name: str) -> tuple[str, PurePosixPath]:
        normalized = raw_name.replace("\\", "/")
        if "\x00" in normalized:
            raise ValueError(f"Null byte in archive entry: {raw_name!r}")
        if normalized.startswith("/"):
            raise ValueError(f"Absolute path in archive entry: {raw_name!r}")
        while normalized.startswith("./"):
            normalized = normalized[2:]
        if normalized.startswith("/"):
            raise ValueError(f"Absolute path in archive entry: {raw_name!r}")
        posix_path = PurePosixPath(normalized)
        parts = posix_path.parts
        if (
            not parts
            or posix_path.is_absolute()
            or any(part == ".." for part in parts)
            or ":" in parts[0]
        ):
            raise ValueError(f"Unsafe path in archive entry: {raw_name!r}")
        return normalized, posix_path

    @classmethod
    def _read_unique_zip_entry(cls, zf: zipfile.ZipFile, entry_name: str) -> bytes:
        matches: list[zipfile.ZipInfo] = []
        for info in zf.infolist():
            raw_normalized = info.filename.replace("\\", "/")
            if "\x00" in raw_normalized:
                raise ValueError(f"Null byte in archive entry: {info.filename!r}")
            if info.is_dir() or raw_normalized.endswith("/"):
                stripped = raw_normalized.rstrip("/")
                while stripped.startswith("./"):
                    stripped = stripped[2:]
                if stripped == entry_name:
                    raise ValueError(f"Archive entry is a directory: {entry_name}")
                continue

            normalized, posix_path = cls._normalize_zip_path(info.filename)
            if normalized == entry_name:
                matches.append(info)
            elif posix_path.name == entry_name:
                raise ValueError(
                    f"Unexpected nested manifest entry in archive: {info.filename!r}"
                )

        if not matches:
            raise ValueError(f"Missing required archive entry: {entry_name}")
        if len(matches) > 1:
            raise ValueError(f"Duplicate archive entry: {entry_name}")
        return zf.read(matches[0])

    def _prepare_db_data(self, db_data) -> dict:
        validator = getattr(self._db, "_validate_db_schema", None)
        if callable(validator):
            valid_schema = validator(db_data)
        else:
            valid_schema = isinstance(db_data, dict) and all(
                isinstance(owner, str)
                and isinstance(section, dict)
                and all(isinstance(subkey, str) for subkey in section)
                for owner, section in db_data.items()
            )
        if not valid_schema:
            raise ValueError("Invalid database schema")

        prepared = copy.deepcopy(db_data)
        inline_section = prepared.get("heroku.inline")
        if isinstance(inline_section, dict):
            inline_section.pop("bot_token", None)

        autofix = getattr(self._db, "process_db_autofix", None)
        if callable(autofix) and not autofix(prepared):
            raise RuntimeError("Attempted to restore broken database")

        return prepared

    def _parse_db_bytes(self, raw_bytes: bytes) -> dict:
        db_data = orjson.loads(raw_bytes.decode("utf-8"))
        return self._prepare_db_data(db_data)

    @staticmethod
    def _validate_db_mods(data) -> dict[str, str]:
        if not isinstance(data, dict) or not all(
            isinstance(key, str) and isinstance(value, str)
            for key, value in data.items()
        ):
            raise ValueError("Invalid modules manifest schema")
        return copy.deepcopy(data)

    def _read_modules(self, raw_bytes: bytes) -> tuple[dict[str, str], dict[str, bytes]]:
        with zipfile.ZipFile(io.BytesIO(raw_bytes)) as modzip:
            db_mods_raw = self._read_unique_zip_entry(modzip, "db_mods.json")
            db_mods = self._validate_db_mods(orjson.loads(db_mods_raw.decode("utf-8")))

            module_files: dict[str, bytes] = {}
            for info in modzip.infolist():
                raw_normalized = info.filename.replace("\\", "/")
                if "\x00" in raw_normalized:
                    raise ValueError(f"Null byte in archive entry: {info.filename!r}")
                if info.is_dir() or raw_normalized.endswith("/"):
                    continue

                normalized, posix_path = self._normalize_zip_path(info.filename)
                if normalized == "db_mods.json":
                    continue

                basename = posix_path.name
                if not basename.endswith(".py"):
                    continue
                if basename.startswith((".", "_")):
                    raise ValueError(
                        f"Unsafe module filename in archive: {info.filename!r}"
                    )
                if not basename.endswith(f"_{self.tg_id}.py"):
                    raise ValueError("Module does not belong to this account")
                if basename in module_files:
                    raise ValueError(f"Duplicate module entry in archive: {basename!r}")
                module_files[basename] = modzip.read(info)

        return db_mods, module_files

    def _parse_mods_backup(
        self, raw_bytes: bytes
    ) -> tuple[dict[str, str], dict[str, bytes] | None]:
        try:
            decoded = orjson.loads(raw_bytes.decode("utf-8"))
        except (UnicodeDecodeError, orjson.JSONDecodeError):
            return self._read_modules(raw_bytes)
        return self._validate_db_mods(decoded), None

    def _read_full_backup(
        self, raw_bytes: bytes
    ) -> tuple[dict, dict[str, str], dict[str, bytes]]:
        with zipfile.ZipFile(io.BytesIO(raw_bytes)) as zf:
            db_raw = self._read_unique_zip_entry(zf, "db.json")
            mods_raw = self._read_unique_zip_entry(zf, "mods.zip")

        db_data = self._parse_db_bytes(db_raw)
        db_mods, module_files = self._read_modules(mods_raw)
        return db_data, db_mods, module_files

    @staticmethod
    def _rollback_files(prev_files: dict[Path, bytes | None]) -> None:
        for path, previous in reversed(list(prev_files.items())):
            try:
                if previous is None:
                    path.unlink(missing_ok=True)
                else:
                    if (
                        path.exists()
                        and not path.is_symlink()
                        and path.read_bytes() == previous
                    ):
                        continue
                    main._atomic_write_text(path, previous)
            except Exception:
                logger.exception("Failed to roll back module file %s", path)

    def _cancel_pending_db_save(self) -> None:
        cancel_handle = getattr(self._db, "_cancel_save_handle", None)
        if callable(cancel_handle):
            cancel_handle()
        if hasattr(self._db, "_save_scheduled"):
            self._db._save_scheduled = False
        cancel_task = getattr(self._db, "_cancel_saving_task", None)
        if callable(cancel_task):
            cancel_task()

    @staticmethod
    def _save_accepts_force(save_fn) -> bool:
        try:
            sig = inspect.signature(save_fn)
        except (TypeError, ValueError):
            return False
        for param in sig.parameters.values():
            if param.kind == inspect.Parameter.VAR_KEYWORD:
                return True
            if param.name == "force" and param.kind in (
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
                inspect.Parameter.KEYWORD_ONLY,
            ):
                return True
        return False

    async def _persist_db(self) -> bool:
        if getattr(self._db, "_redis", None) and callable(
            getattr(self._db, "remote_force_save", None)
        ):
            self._cancel_pending_db_save()
            try:
                orjson.dumps(self._db, option=orjson.OPT_NON_STR_KEYS)
                return bool(await self._db.remote_force_save())
            except Exception:
                logger.exception("Failed to persist restored database to Redis")
                return False
        if self._save_accepts_force(self._db.save):
            return bool(self._db.save(force=True))
        return bool(self._db.save())

    async def _apply_restore(
        self,
        *,
        db_data: dict | None = None,
        db_mods: dict[str, str] | None = None,
        module_files: dict[str, bytes] | None = None,
    ) -> None:
        prev_db = copy.deepcopy(dict(self._db))
        was_blocked = bool(getattr(self._db, "_writes_blocked", False))
        prev_warned = bool(getattr(self._db, "_write_block_warned", False))
        has_corrupt_backup = hasattr(self._db, "_corrupt_backup_path")
        prev_corrupt_backup = getattr(self._db, "_corrupt_backup_path", None)
        has_block_reason = hasattr(self._db, "_write_block_reason")
        prev_block_reason = getattr(self._db, "_write_block_reason", None)
        prev_last_saved = getattr(self._db, "_last_saved_data", None)
        prev_redis_dirty = bool(getattr(self._db, "_redis_dirty", False))
        has_saved_cells = hasattr(self._db, "_saved_cells")
        prev_saved_cells = (
            dict(self._db._saved_cells) if has_saved_cells else None
        )
        has_saved_owners = hasattr(self._db, "_saved_owners")
        prev_saved_owners = (
            set(self._db._saved_owners) if has_saved_owners else None
        )
        has_dirty_keys = hasattr(self._db, "_dirty_keys")
        prev_dirty_keys = (
            set(self._db._dirty_keys) if has_dirty_keys else None
        )
        has_full_sync = hasattr(self._db, "_full_sync_needed")
        prev_full_sync = (
            bool(self._db._full_sync_needed) if has_full_sync else False
        )
        has_replace_corrupt = hasattr(self._db, "_replace_corrupt_on_save")
        prev_replace_corrupt = (
            bool(self._db._replace_corrupt_on_save) if has_replace_corrupt else False
        )
        prev_files: dict[Path, bytes | None] = {}

        if db_data is None and was_blocked:
            raise RuntimeError("Database writes are blocked")

        if module_files:
            loader.LOADED_MODULES_PATH.mkdir(parents=True, exist_ok=True)
            try:
                for filename, content in module_files.items():
                    target = loader.LOADED_MODULES_PATH / filename
                    if target.is_symlink():
                        raise ValueError(f"Refusing to overwrite symlink: {target}")
                    if target not in prev_files:
                        prev_files[target] = (
                            target.read_bytes() if target.exists() else None
                        )
                    main._atomic_write_text(target, content)
            except Exception:
                self._rollback_files(prev_files)
                raise

        discarded_options: list[tuple[object, object]] = []
        registry = getattr(self, "allmodules", None)
        try:
            self._cancel_pending_db_save()

            if db_data is not None:
                self._db.clear()
                self._db.update(db_data)
                unblock = getattr(self._db, "unblock_writes", None)
                if callable(unblock):
                    unblock()

            if db_mods is not None:
                loader_section = self._db.setdefault("LoaderMod", {})
                if not isinstance(loader_section, dict):
                    loader_section = {}
                    self._db["LoaderMod"] = loader_section
                loader_section["loaded_modules"] = dict(db_mods)

            if hasattr(self._db, "_last_saved_data"):
                self._db._last_saved_data = None

            # Discard stale pending config markers BEFORE awaiting persistence so
            # _config_autosaver cannot flush old settings into the restored DB
            # while an async save (e.g. Redis) is in flight.
            if db_data is not None and registry is not None:
                for mod in registry.modules + registry.libraries:
                    config = getattr(mod, "config", None)
                    config_map = getattr(config, "_config", None)
                    marked = (
                        [
                            (option, getattr(option, "_save_marker"))
                            for option in config_map.values()
                            if hasattr(option, "_save_marker")
                        ]
                        if isinstance(config_map, dict)
                        else []
                    )
                    loader.save_module_config(mod, discard=True)
                    for option, marker in marked:
                        if not hasattr(option, "_save_marker"):
                            discarded_options.append((option, marker))

            saved = await self._persist_db()
            if not saved:
                raise RuntimeError("Failed to save restored database")
            self._cancel_pending_db_save()
        except Exception:
            for option, marker in discarded_options:
                if not hasattr(option, "_save_marker"):
                    option._save_marker = marker
            self._cancel_pending_db_save()
            self._db.clear()
            self._db.update(prev_db)
            if hasattr(self._db, "_writes_blocked"):
                self._db._writes_blocked = was_blocked
            if hasattr(self._db, "_write_block_warned"):
                self._db._write_block_warned = prev_warned
            if has_corrupt_backup:
                self._db._corrupt_backup_path = prev_corrupt_backup
            if has_block_reason:
                self._db._write_block_reason = prev_block_reason
            if hasattr(self._db, "_last_saved_data"):
                self._db._last_saved_data = prev_last_saved
            if hasattr(self._db, "_redis_dirty"):
                self._db._redis_dirty = prev_redis_dirty
            if has_saved_cells:
                self._db._saved_cells = prev_saved_cells
            if has_saved_owners:
                self._db._saved_owners = prev_saved_owners
            if has_dirty_keys:
                self._db._dirty_keys = prev_dirty_keys
            if has_full_sync:
                self._db._full_sync_needed = prev_full_sync
            if has_replace_corrupt:
                self._db._replace_corrupt_on_save = prev_replace_corrupt
            self._rollback_files(prev_files)
            raise

        # If anything re-marked a module config while persistence was awaiting,
        # discard that too before the follow-up restart flushes configs.
        if db_data is not None and registry is not None:
            for mod in registry.modules + registry.libraries:
                config = getattr(mod, "config", None)
                config_map = getattr(config, "_config", None)
                if isinstance(config_map, dict) and any(
                    hasattr(option, "_save_marker") for option in config_map.values()
                ):
                    loader.save_module_config(mod, discard=True)

    async def _restore_all(self, raw_bytes: bytes) -> None:
        if not raw_bytes:
            raise ValueError("Empty backup archive")
        db_data, db_mods, module_files = self._read_full_backup(raw_bytes)
        await self._apply_restore(
            db_data=db_data,
            db_mods=db_mods,
            module_files=module_files,
        )

    @staticmethod
    def _normalize_channel_id(channel_id) -> int | None:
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

    def _unsafe_channel_message(self) -> str:
        try:
            text = self.strings["backup_unsafe_channel"]
        except KeyError:
            text = ""
        if not text or text.startswith("Unknown strings:"):
            return (
                "<tg-emoji emoji-id=5121063440311386962>❌</tg-emoji> "
                "<b>Backup aborted: the <code>ratko-userbot</code> channel is "
                "unsafe (it is public, not owned by you, or contains extra "
                "participants/bots).</b> Remove extra members or old bots from "
                "<code>ratko-userbot</code> and try again."
            )
        return text

    def _get_normalized_channel_id(self, channel_id) -> int | None:
        normalizer = getattr(self._db, "_normalize_channel_id", None)
        if callable(normalizer):
            return normalizer(channel_id)
        return self._normalize_channel_id(channel_id)

    async def _assert_backup_destination(self) -> int:
        normalized_id = self._get_normalized_channel_id(
            getattr(self, "_content_channel_id", None)
        )
        if not normalized_id or not await utils.is_private_asset_channel(
            self._client, PeerChannel(normalized_id)
        ):
            raise PermissionError(
                "Refusing to send backup to an unsafe content channel"
            )
        self._content_channel_id = normalized_id
        return normalized_id

    async def client_ready(self):
        self._content_channel_id = await utils.wait_for_content_channel(self._db)

        if not self.get("period") and self.inline.init_complete and getattr(
            self.inline, "bot", None
        ):
            await self.inline.bot.send_photo(
                self.tg_id,
                photo="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
                caption=self.strings["period"],
                reply_markup=self.inline.generate_markup(
                    utils.chunks(
                        [
                            {
                                "text": f"🕰 {i} h",
                                "callback": self._set_backup_period,
                                "args": (i,),
                            }
                            for i in [1, 2, 4, 6, 8, 12, 24, 48, 168]
                        ],
                        3,
                    )
                    + [
                        [
                            {
                                "text": "🚫 Never",
                                "callback": self._set_backup_period,
                                "args": (0,),
                            }
                        ]
                    ]
                ),
            )

    async def _set_backup_period(self, call: BotInlineCall, value: int):
        if not value:
            self.set("period", "disabled")
            self._notify_schedule_changed()
            await self.inline.bot(
                call.answer(
                    self.strings["never_bot"].format(prefix=self.get_prefix()),
                    show_alert=True,
                )
            )
            await call.delete()
            return

        self.set("period", value * 60 * 60)
        self.set("last_backup", round(time.time()))
        self._notify_schedule_changed(start_loop=True)

        await self.inline.bot(
            call.answer(
                self.strings["saved_bot"].format(prefix=self.get_prefix()),
                show_alert=True,
            )
        )
        await call.delete()

    @loader.command()
    async def set_backup_period(self, message: Message):
        """[time] | set your backup bd period"""
        args = utils.get_args_raw(message).strip()
        if (
            not args
            or not args.isascii()
            or not args.isdigit()
            or len(args) > 4
            or (hours := int(args)) not in range(200)
        ):
            await utils.answer(message, self.strings["invalid_args"])
            return

        if not hours:
            self.set("period", "disabled")
            self._notify_schedule_changed()
            await utils.answer(
                message,
                f"<b>{self.strings['never'].format(prefix=self.get_prefix())}</b>",
            )
            return

        period = hours * 60 * 60
        self.set("period", period)
        self.set("last_backup", round(time.time()))
        self._notify_schedule_changed(start_loop=True)
        await utils.answer(
            message, f"<b>{self.strings['saved'].format(prefix=self.get_prefix())}</b>"
        )

    @staticmethod
    def _is_enabled_period(period) -> bool:
        return (
            period != "disabled"
            and isinstance(period, (int, float))
            and not isinstance(period, bool)
            and math.isfinite(period)
            and period > 0
        )

    @staticmethod
    def _format_alert_text(text: str) -> str:
        plain = html.unescape(re.sub(r"<[^>]+>", "", text)).strip()
        return plain[:200]

    @loader.loop(interval=1, autostart=True)
    async def handler(self):
        try:
            self._schedule_changed.clear()
            period = self.get("period")
            if not self._is_enabled_period(period):
                await self._schedule_changed.wait()
                return

            last_backup = self.get("last_backup")
            if (
                not isinstance(last_backup, (int, float))
                or isinstance(last_backup, bool)
                or not math.isfinite(last_backup)
                or not last_backup
            ):
                last_backup = round(time.time())
                self.set("last_backup", last_backup)

            remaining = (last_backup + period) - time.time()
            if remaining > 0:
                try:
                    await asyncio.wait_for(
                        self._schedule_changed.wait(),
                        timeout=remaining,
                    )
                    return
                except asyncio.TimeoutError:
                    pass

                period = self.get("period")
                last_backup = self.get("last_backup")
                if (
                    not self._is_enabled_period(period)
                    or not isinstance(last_backup, (int, float))
                    or isinstance(last_backup, bool)
                    or not math.isfinite(last_backup)
                    or (last_backup + period) - time.time() > 0
                ):
                    return

            backup_topic_id = await utils.get_topic_id(self._db, "Backups")
            if not backup_topic_id:
                logger.error("Backups topic not found in database")
                await self._wait_backoff()
                return

            content_channel_id = getattr(
                self, "_content_channel_id", None
            ) or self._db.get("heroku.forums", "channel_id", None)
            if not content_channel_id:
                logger.error("Content channel not found in database")
                await self._wait_backoff()
                return
            self._content_channel_id = content_channel_id

            bot = getattr(getattr(self, "inline", None), "bot", None)
            if bot is None:
                logger.warning("Inline bot is unavailable; skipping automatic backup")
                await self._wait_backoff()
                return

            try:
                channel_id = await self._assert_backup_destination()
            except PermissionError:
                logger.warning(
                    "Refusing to send automatic backup: ratko-userbot channel %s is "
                    "unsafe (remove extra members or old bots from ratko-userbot)",
                    self._content_channel_id,
                )
                await self._wait_backoff()
                return

            db_bytes = orjson.dumps(
                self._db, option=orjson.OPT_INDENT_2 | orjson.OPT_NON_STR_KEYS
            )
            mods_bytes, _ = self._build_mods_zip()

            archive = io.BytesIO()
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
                z.writestr("db.json", db_bytes)
                z.writestr("mods.zip", mods_bytes)

            archive.seek(0)
            archive.name = f"backup-{datetime.datetime.now():%d-%m-%Y-%H-%M}.backup"

            await bot.send_document(
                int(f"-100{channel_id}"),
                archive,
                reply_markup=self.inline.generate_markup(
                    [
                        [
                            {
                                "text": "↪️ Restore this",
                                "data": "heroku/backupall/restore/confirm",
                            }
                        ]
                    ]
                ),
                message_thread_id=backup_topic_id,
            )

            self.set("last_backup", round(time.time()))
        except (asyncio.CancelledError, loader.StopLoop):
            raise
        except Exception:
            logger.exception("RatkoBackup failed")
            await self._wait_backoff()

    @loader.callback_handler()
    async def restore(self, call: BotInlineCall):
        if call.data not in (
            "heroku/backupall/restore", "heroku/backupall/restore/confirm"
        ):
            return
        chat = getattr(getattr(call, "message", None), "chat", None)
        raw_channel_id = getattr(self, "_content_channel_id", None) or self._db.get(
            "heroku.forums", "channel_id", None
        )
        channel_id = self._get_normalized_channel_id(raw_channel_id)
        if not channel_id or getattr(chat, "id", None) != int(f"-100{channel_id}"):
            return

        if call.data == "heroku/backupall/restore/confirm":
            await utils.answer(
                call,
                "❓ <b>Are you sure?</b>",
                reply_markup={
                    "text": "✅ Yes",
                    "data": "heroku/backupall/restore",
                },
            )
            return

        try:
            messages = await self._client.get_messages(
                chat.id, ids=[call.message.message_id]
            )
            if not messages or messages[0] is None:
                raise RuntimeError("Backup message not found")
            file = await messages[0].download_media(bytes)
            await self._restore_all(file)

            await self.inline.bot(
                call.answer(self.strings["all_restored_bot"], show_alert=True)
            )
            await self.invoke("restart", "-f", peer=call.message.chat.id)
        except Exception:
            logger.exception("Restore from backupall failed")
            alert_text = self._format_alert_text(
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                )
            )
            await self.inline.bot(call.answer(alert_text, show_alert=True))

    def _convert(self, backup):
        fixed = re.sub(r"(hikka\.)(\S+\":)", lambda m: "heroku." + m.group(2), backup)
        txt = io.BytesIO(fixed.encode())
        txt.name = f"db-converted-{datetime.datetime.now():%d-%m-%Y-%H-%M}.json"
        return txt

    @staticmethod
    def _message_id(message) -> int:
        return getattr(message, "message_id", None) or message.id

    async def convert(self, call: BotInlineCall, ans, file):
        match ans:
            case "y":
                await utils.answer(call, self.strings["converting_db"])
                backup = self._convert(file)
                await self._send_db_backup(call, backup)
            case _:
                await utils.answer(
                    call,
                    self.strings["advice_converting"],
                    reply_markup=[[{"text": "🔻 Close", "action": "close"}]],
                )

    @loader.command()
    async def backupdb(self, message: Message):
        txt = io.BytesIO(
            orjson.dumps(self._db, option=orjson.OPT_INDENT_2 | orjson.OPT_NON_STR_KEYS)
        )
        txt.name = f"db-backup-{datetime.datetime.now():%d-%m-%Y-%H-%M}.json"
        await self._send_db_backup(message, txt)

    async def _send_db_backup(self, message, txt):
        if not getattr(self, "_content_channel_id", None):
            self._content_channel_id = await utils.wait_for_content_channel(self._db)

        backup_topic_id = await utils.get_topic_id(self._db, "Backups")
        if not backup_topic_id:
            logger.error("Backups topic not found in database")
            await utils.answer(
                message,
                self.strings["backup_topic_missing"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        try:
            channel_id = await self._assert_backup_destination()
        except PermissionError:
            logger.warning(
                "Refusing to send database backup: ratko-userbot channel %s is unsafe",
                self._content_channel_id,
            )
            await utils.answer(message, self._unsafe_channel_message())
            return
        backup_msg = await self.inline.bot.send_document(
            int(f"-100{channel_id}"),
            txt,
            caption=self.strings["backup_caption"].format(
                prefix=utils.escape_html(self.get_prefix())
            ),
            message_thread_id=backup_topic_id,
        )

        await utils.answer(
            message,
            self.strings["backup_sent"].format(
                f"https://t.me/c/{channel_id}/{backup_topic_id}/{self._message_id(backup_msg)}"
            ),
        )

    @loader.command()
    async def restoredb(self, message: Message):
        if not (reply := await message.get_reply_message()) or not reply.media:
            await utils.answer(
                message,
                self.strings["reply_to_file"],
            )
            return

        file = await reply.download_media(bytes)
        if not file:
            await utils.answer(
                message,
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        try:
            raw_text = file.decode()
        except UnicodeDecodeError:
            await utils.answer(
                message, self.strings["probably_zip"].format(self.get_prefix())
            )
            return

        try:
            decoded_text = orjson.loads(raw_text)
        except orjson.JSONDecodeError:
            await utils.answer(
                message,
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        if re.search(r'"(hikka\.)(\S+\":)', raw_text):
            await utils.answer(
                message,
                self.strings["db_warning"],
                reply_markup=[
                    {
                        "text": "❌",
                        "callback": self.convert,
                        "args": (
                            "n",
                            raw_text,
                        ),
                    },
                    {
                        "text": "✅",
                        "callback": self.convert,
                        "args": (
                            "y",
                            raw_text,
                        ),
                    },
                ],
            )
            return

        try:
            validated_db = self._prepare_db_data(decoded_text)
            await self._apply_restore(db_data=validated_db)
        except Exception:
            logger.exception("Restore database failed")
            await utils.answer(
                message,
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        await utils.answer(message, self.strings["db_restored"])
        await self.invoke("restart", "-f", peer=message.peer_id)

    @loader.command()
    async def backupmods(self, message: Message):
        mods_bytes, mods_quantity = self._build_mods_zip()
        archive = io.BytesIO(mods_bytes)
        archive.name = f"mods-{datetime.datetime.now():%d-%m-%Y-%H-%M}.zip"

        if not getattr(self, "_content_channel_id", None):
            self._content_channel_id = await utils.wait_for_content_channel(self._db)

        backup_topic_id = await utils.get_topic_id(self._db, "Backups")
        if not backup_topic_id:
            logger.error("Backups topic not found in database")
            await utils.answer(
                message,
                self.strings["backup_topic_missing"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        try:
            channel_id = await self._assert_backup_destination()
        except PermissionError:
            logger.warning(
                "Refusing to send modules backup: ratko-userbot channel %s is unsafe",
                self._content_channel_id,
            )
            await utils.answer(message, self._unsafe_channel_message())
            return
        backup_msg = await self.inline.bot.send_document(
            int(f"-100{channel_id}"),
            archive,
            caption=self.strings["modules_backup"].format(
                mods_quantity,
                utils.escape_html(self.get_prefix()),
            ),
            message_thread_id=backup_topic_id,
        )

        await utils.answer(
            message,
            self.strings["backup_sent"].format(
                f"https://t.me/c/{channel_id}/{backup_topic_id}/{self._message_id(backup_msg)}"
            ),
        )

    @loader.command()
    async def restoremods(self, message: Message):
        if not (reply := await message.get_reply_message()) or not reply.media:
            await utils.answer(message, self.strings["reply_to_file"])
            return

        file = await reply.download_media(bytes)
        try:
            if not file:
                raise ValueError("Empty backup file")
            db_mods, module_files = self._parse_mods_backup(file)
            await self._apply_restore(db_mods=db_mods, module_files=module_files)
        except Exception:
            logger.exception("Unable to restore modules")
            await utils.answer(
                message,
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        await utils.answer(message, self.strings["mods_restored"])
        await self.invoke("restart", "-f", peer=message.peer_id)

    @loader.command()
    async def backupall(self, message: Message):
        if not getattr(self, "_content_channel_id", None):
            self._content_channel_id = await utils.wait_for_content_channel(self._db)

        backup_topic_id = await utils.get_topic_id(self._db, "Backups")
        if not backup_topic_id:
            logger.error("Backups topic not found in database")
            await utils.answer(
                message,
                self.strings["backup_topic_missing"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        try:
            channel_id = await self._assert_backup_destination()
        except PermissionError:
            logger.warning(
                "Refusing to send full backup: ratko-userbot channel %s is unsafe",
                self._content_channel_id,
            )
            await utils.answer(message, self._unsafe_channel_message())
            return

        db_bytes = orjson.dumps(
            self._db, option=orjson.OPT_INDENT_2 | orjson.OPT_NON_STR_KEYS
        )
        mods_bytes, _ = self._build_mods_zip()

        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("db.json", db_bytes)
            z.writestr("mods.zip", mods_bytes)

        archive.seek(0)
        archive.name = f"heroku-{datetime.datetime.now():%d-%m-%Y-%H-%M}.backup"

        backup_msg = await self.inline.bot.send_document(
            int(f"-100{channel_id}"),
            archive,
            caption=self.strings["backupall_info"].format(
                prefix=utils.escape_html(self.get_prefix()),
            ),
            reply_markup=self.inline.generate_markup(
                [
                    [
                        {
                            "text": "↪️ Restore this",
                            "data": "heroku/backupall/restore/confirm",
                        },
                    ],
                ],
            ),
            message_thread_id=backup_topic_id,
        )

        await utils.answer(
            message,
            self.strings["backupall_sent"].format(
                f"https://t.me/c/{channel_id}/{backup_topic_id}/{self._message_id(backup_msg)}"
            ),
        )

    @loader.command()
    async def restoreall(self, message: Message):
        if not (reply := await message.get_reply_message()) or not reply.media:
            await utils.answer(message, self.strings["reply_to_file"])
            return

        status_message = await utils.answer(message, self.strings["restoring_backup"])
        file = await reply.download_media(bytes)
        try:
            await self._restore_all(file)
        except Exception:
            logger.exception("Restore all failed")
            await utils.answer(
                status_message,
                self.strings["restore_failed"].format(
                    prefix=utils.escape_html(self.get_prefix())
                ),
            )
            return

        await utils.answer(status_message, self.strings["all_restored"])
        await self.invoke("restart", "-f", peer=message.peer_id)
