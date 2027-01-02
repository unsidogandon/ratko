"""Checks the commands' security"""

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

import collections
import functools
import logging
import math
import time
import typing
from collections.abc import Callable

from herokutl.hints import EntityLike
from herokutl.tl.functions.messages import GetFullChatRequest
from herokutl.tl.types import ChatParticipantAdmin, ChatParticipantCreator, Message
from herokutl.utils import get_display_name

from . import main, utils
from .database import Database
from .tl_cache import CustomTelegramClient
from .types import Command

logger = logging.getLogger(__name__)

OWNER = 1 << 0
SUDO = 1 << 1
SUPPORT = 1 << 2
GROUP_OWNER = 1 << 3
GROUP_ADMIN_ADD_ADMINS = 1 << 4
GROUP_ADMIN_CHANGE_INFO = 1 << 5
GROUP_ADMIN_BAN_USERS = 1 << 6
GROUP_ADMIN_DELETE_MESSAGES = 1 << 7
GROUP_ADMIN_PIN_MESSAGES = 1 << 8
GROUP_ADMIN_INVITE_USERS = 1 << 9
GROUP_ADMIN = 1 << 10
GROUP_MEMBER = 1 << 11
PM = 1 << 12
EVERYONE = 1 << 13

BITMAP = {
    "OWNER": OWNER,
    "GROUP_OWNER": GROUP_OWNER,
    "GROUP_ADMIN_ADD_ADMINS": GROUP_ADMIN_ADD_ADMINS,
    "GROUP_ADMIN_CHANGE_INFO": GROUP_ADMIN_CHANGE_INFO,
    "GROUP_ADMIN_BAN_USERS": GROUP_ADMIN_BAN_USERS,
    "GROUP_ADMIN_DELETE_MESSAGES": GROUP_ADMIN_DELETE_MESSAGES,
    "GROUP_ADMIN_PIN_MESSAGES": GROUP_ADMIN_PIN_MESSAGES,
    "GROUP_ADMIN_INVITE_USERS": GROUP_ADMIN_INVITE_USERS,
    "GROUP_ADMIN": GROUP_ADMIN,
    "GROUP_MEMBER": GROUP_MEMBER,
    "PM": PM,
    "EVERYONE": EVERYONE,
}

GROUP_ADMIN_ANY = (
    GROUP_ADMIN_ADD_ADMINS
    | GROUP_ADMIN_CHANGE_INFO
    | GROUP_ADMIN_BAN_USERS
    | GROUP_ADMIN_DELETE_MESSAGES
    | GROUP_ADMIN_PIN_MESSAGES
    | GROUP_ADMIN_INVITE_USERS
    | GROUP_ADMIN
)

DEFAULT_PERMISSIONS = OWNER
PUBLIC_PERMISSIONS = GROUP_OWNER | GROUP_ADMIN_ANY | GROUP_MEMBER | PM

ALL = (1 << 13) - 1


class SecurityGroup(typing.NamedTuple):
    """Represents a security group"""

    name: str
    users: list[int]
    permissions: list[dict]


def owner(func: Command) -> Command:
    return _sec(func, OWNER)


def _deprecated(name: str) -> Callable:
    def decorator(func: Command) -> Command:
        logger.debug("Using deprecated decorator `%s`, which will have no effect", name)
        return func

    return decorator


sudo = _deprecated("sudo")
support = _deprecated("support")


def group_owner(func: Command) -> Command:
    return _sec(func, GROUP_OWNER)


def group_admin_add_admins(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_ADD_ADMINS)


def group_admin_change_info(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_CHANGE_INFO)


def group_admin_ban_users(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_BAN_USERS)


def group_admin_delete_messages(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_DELETE_MESSAGES)


def group_admin_pin_messages(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_PIN_MESSAGES)


def group_admin_invite_users(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN_INVITE_USERS)


def group_admin(func: Command) -> Command:
    return _sec(func, GROUP_ADMIN)


def group_member(func: Command) -> Command:
    return _sec(func, GROUP_MEMBER)


def pm(func: Command) -> Command:
    return _sec(func, PM)


def unrestricted(func: Command) -> Command:
    return _sec(func, ALL)


def inline_everyone(func: Command) -> Command:
    return _sec(func, EVERYONE)


def _sec(func: Command, flags: int) -> Command:
    prev = getattr(func, "security", 0)
    func.security = prev | OWNER | flags
    return func


_CHANNEL_EDIT_CACHE_TTL = 30.0
_CHANNEL_EDIT_NEGATIVE_CACHE_TTL = 3.0
_CHANNEL_EDIT_CACHE_MAX = 512


async def _resolve_channel_editor_uncached(
    client: CustomTelegramClient,
    chat_id: int,
    message_id: int,
) -> int | None:
    """Resolve the admin user_id for a broadcast channel edit via admin log."""
    async for log_event in client.iter_admin_log(
        chat_id,
        limit=10,
        edit=True,
    ):
        prev_message = getattr(
            getattr(log_event, "action", None), "prev_message", None
        )
        if prev_message is None and getattr(log_event, "changed_message", False):
            prev_message = getattr(log_event, "old", None)
        if (
            prev_message is not None
            and getattr(prev_message, "id", None) == message_id
        ):
            return getattr(log_event, "user_id", None)
    return None


class SecurityManager:
    """Manages command execution security policy"""

    def __init__(self, client: CustomTelegramClient, db: Database):
        self._client = client
        self._db = db
        self._cache: dict[int, dict] = {}
        self._channel_edit_cache: collections.OrderedDict[
            tuple[int, int, typing.Any], tuple[float, int | None]
        ] = collections.OrderedDict()
        self._last_warning: int = 0
        self._sgroups: dict[str, SecurityGroup] = {}
        self._rights_last_reload: float = 0.0
        self._rights_reload_interval: float = 1.0

        self._any_admin = self.any_admin = db.get(__name__, "any_admin", False)
        self._default = self.default = db.get(__name__, "default", DEFAULT_PERMISSIONS)
        self._tsec_chat = self.tsec_chat = db.pointer(__name__, "tsec_chat", [])
        self._tsec_user = self.tsec_user = db.pointer(__name__, "tsec_user", [])
        self._owner = self.owner = db.pointer(__name__, "owner", [])
        self._all_users = self.all_users = db.pointer(__name__, "all_users", [])

        self._reload_rights(force=True)

    def apply_sgroups(self, sgroups: dict[str, SecurityGroup]):
        """Apply security groups"""
        self._sgroups = sgroups

    @staticmethod
    def _is_rule_expired(rule: dict, now: float | None = None) -> bool:
        if not isinstance(rule, dict):
            return True
        expires = rule.get("expires")
        if expires is None or expires is False or expires == 0:
            return False
        if (
            not isinstance(expires, (int, float))
            or isinstance(expires, bool)
            or not math.isfinite(expires)
        ):
            return True
        return expires <= (time.time() if now is None else now)

    @staticmethod
    def _unwrap_callable(func: typing.Any) -> typing.Any:
        while isinstance(func, functools.partial):
            func = func.func
        return func

    @classmethod
    def _handler_module_names(cls, handler: typing.Any) -> set[str]:
        names: set[str] = set()
        if handler is None:
            return names
        target = cls._unwrap_callable(handler)
        owner = getattr(target, "__self__", None)
        if owner is not None:
            cls_name = getattr(owner.__class__, "__name__", None)
            if isinstance(cls_name, str) and cls_name:
                names.add(cls_name.lower())
            mod_name = getattr(owner, "name", None)
            if isinstance(mod_name, str) and mod_name:
                names.add(mod_name.lower())
            cls_strings = getattr(owner.__class__, "strings", None)
            if isinstance(cls_strings, dict):
                str_name = cls_strings.get("name")
                if isinstance(str_name, str) and str_name:
                    names.add(str_name.lower())
        qualname = getattr(target, "__qualname__", None)
        if isinstance(qualname, str) and "." in qualname:
            names.add(qualname.split(".", 1)[0].lower())
        return names

    def _extract_command(
        self,
        message: Message,
        user_id: int | None = None,
        usernames: set[str] | None = None,
    ) -> str:
        raw_text = getattr(message, "raw_text", None)
        if not isinstance(raw_text, str) or not raw_text:
            return ""

        prefixes: list[str] | None = None
        if self._db is not None and (
            hasattr(self._db, "get_nocopy") or hasattr(self._db, "get")
        ):
            try:
                prefixes = utils.normalize_prefixes(
                    utils.user_prefixes(
                        self._db,
                        main.__name__,
                        user_id,
                        getattr(self._client, "tg_id", None),
                    )
                )
            except Exception:
                prefixes = None

        if not prefixes:
            for container in (
                getattr(self._client, "dispatcher", None),
                getattr(self._client, "loader", None),
            ):
                if container is None:
                    continue
                get_prefix = getattr(container, "get_prefix", None)
                if not callable(get_prefix):
                    continue
                try:
                    try:
                        val = get_prefix(user_id)
                    except TypeError:
                        val = get_prefix()
                    prefixes = utils.normalize_prefixes(val)
                except Exception:
                    prefixes = None
                if prefixes:
                    break

        if prefixes:
            ordered = sorted(prefixes, key=len, reverse=True)
            stripped = None
            for prefix in ordered:
                if raw_text.startswith(prefix):
                    stripped = raw_text[len(prefix) :]
                    break
            if stripped is None:
                return ""
        else:
            stripped = raw_text[1:]

        parts = stripped.split()
        if not parts:
            return ""

        cmd = parts[0].strip()
        if usernames and "@" in cmd:
            head, mention = cmd.split("@", maxsplit=1)
            if mention.lower() in {u.lower() for u in usernames}:
                cmd = head
        return cmd

    def _resolve_command_target(
        self,
        cmd_raw: str,
    ) -> tuple[str | None, list[Command]]:
        """Resolve a raw command/alias token in Modules.dispatch_candidates() order:
        1. Exact command in loader.commands
        2. User alias in loader.aliases
        3. Decorator alias via loader.find_alias(cmd, include_legacy=False)
        """
        if not isinstance(cmd_raw, str):
            return None, []
        cmd_clean = cmd_raw.split("@", maxsplit=1)[0].strip()
        if not cmd_clean:
            return None, []

        cmd_lower = cmd_clean.lower()
        loader = getattr(self._client, "loader", None)
        if loader is None:
            return cmd_lower, []

        commands = getattr(loader, "commands", None)
        has_commands_table = isinstance(commands, dict)
        commands_dict = commands if has_commands_table else {}
        cmd_handlers_map = getattr(loader, "_command_handlers", None)
        if not isinstance(cmd_handlers_map, dict):
            cmd_handlers_map = {}

        def _handlers_for(
            name: str, *, alias_lower: str | None = None
        ) -> list[Command]:
            if alias_lower is not None:
                alias_handlers_map = getattr(loader, "_alias_handlers", None)
                if isinstance(alias_handlers_map, dict):
                    specific = alias_handlers_map.get(alias_lower)
                    if specific:
                        return list(specific)
            handlers = list(cmd_handlers_map.get(name) or ())
            if name in commands_dict and commands_dict[name] not in handlers:
                handlers.append(commands_dict[name])
            return handlers

        # 1. Direct command always takes precedence over any alias
        if has_commands_table and (
            cmd_lower in commands_dict or cmd_clean in commands_dict
        ):
            matched_key = cmd_lower if cmd_lower in commands_dict else cmd_clean
            return matched_key.lower(), _handlers_for(matched_key)

        # 2. User aliases (loader.aliases) take precedence over decorator aliases
        aliases = getattr(loader, "aliases", None)
        if isinstance(aliases, dict):
            user_target = aliases.get(cmd_lower)
            if isinstance(user_target, str) and user_target.strip():
                target_name = user_target.strip().split(maxsplit=1)[0].lower()
                if not has_commands_table or target_name in commands_dict:
                    return target_name, _handlers_for(target_name)

        # 3. Decorator aliases via loader.find_alias(..., include_legacy=False)
        find_alias = getattr(loader, "find_alias", None)
        if callable(find_alias):
            try:
                dec_target = find_alias(cmd_clean, include_legacy=False)
            except TypeError:
                dec_target = find_alias(cmd_clean)
            if isinstance(dec_target, str) and dec_target.strip():
                target_name = dec_target.strip().split(maxsplit=1)[0].lower()
                if not has_commands_table or target_name in commands_dict:
                    return target_name, _handlers_for(
                        target_name, alias_lower=cmd_lower
                    )

        # Compatibility fallback for minimal test stubs that only provide
        # find_alias(cmd, include_legacy=True) without exposing loader.aliases
        if not isinstance(aliases, dict) and callable(find_alias):
            try:
                legacy_target = find_alias(cmd_clean, include_legacy=True)
            except TypeError:
                legacy_target = None
            if isinstance(legacy_target, str) and legacy_target.strip():
                target_name = legacy_target.strip().split(maxsplit=1)[0].lower()
                if not has_commands_table or target_name in commands_dict:
                    return target_name, _handlers_for(target_name)

        return cmd_lower, []

    def _reload_rights(self, *, force: bool = False):
        """
        Internal method to ensure that account owner is always in the owner list,
        to clear out outdated tsec rules and to remove prefixes of users, that is
        not in any security group
        """
        now = time.monotonic()
        if not force and now - self._rights_last_reload < self._rights_reload_interval:
            return

        self._rights_last_reload = now
        now_ts = time.time()
        dirty = False
        sgroup_dirty = False

        if self._client.tg_id not in self._owner:
            self._owner.append(self._client.tg_id)
            dirty = True

        for info in self._tsec_user.copy():
            if self._is_rule_expired(info, now_ts):
                self._tsec_user.remove(info)
                dirty = True

        for info in self._tsec_chat.copy():
            if self._is_rule_expired(info, now_ts):
                self._tsec_chat.remove(info)
                dirty = True

        sgroup_users = []
        for group_name, g in list(self._sgroups.items()):
            kept = [
                perm
                for perm in g.permissions
                if not self._is_rule_expired(perm, now_ts)
            ]
            if len(kept) != len(g.permissions):
                if isinstance(g.permissions, list):
                    g.permissions[:] = kept
                else:
                    self._sgroups[group_name] = SecurityGroup(
                        g.name, list(g.users), kept
                    )
                sgroup_dirty = True
                dirty = True
            for u in g.users:
                sgroup_users.append(u)

        if sgroup_dirty:
            self._db.set(
                "HerokuSecurityMod",
                "sgroups",
                {
                    name: (
                        group._asdict() if hasattr(group, "_asdict") else group
                    )
                    for name, group in self._sgroups.items()
                },
            )

        tsec_users = [rule["target"] for rule in self._tsec_user]
        ub_owners = self.owner.copy()

        all_users = set(sgroup_users + tsec_users + ub_owners)

        if set(self._all_users) != all_users:
            self._all_users.clear()
            self._all_users.extend(all_users)
            dirty = True

        prefixes = self._db.get(main.__name__, "command_prefixes", {})
        valid_prefixes = prefixes.copy()

        for id_ in prefixes.copy():
            try:
                allowed = int(id_) in all_users
            except (TypeError, ValueError):
                allowed = False

            if not allowed:
                del valid_prefixes[id_]

        if valid_prefixes != prefixes:
            prefixes.clear()
            prefixes.update(valid_prefixes)
            dirty = True

        if dirty:
            self._db.set(main.__name__, "command_prefixes", prefixes)

    def add_rule(
        self,
        target_type: str,
        target: EntityLike,
        rule: str,
        duration: int,
    ):
        """
        Adds a targeted security rule

        :param target_type: "user" or "chat"
        :param target: target entity
        :param rule: rule name
        :param duration: rule duration in seconds
        :return: None
        """
        match target_type:
            case "chat":
                target_list = self._tsec_chat
            case "user":
                target_list = self._tsec_user
            case _:
                raise ValueError(f"Invalid target_type: {target_type}")

        if all(
            not rule.startswith(rule_type)
            for rule_type in {"command", "module", "inline"}
        ):
            raise ValueError(f"Invalid rule: {rule}")

        if duration < 0:
            raise ValueError(f"Invalid duration: {duration}")

        target_list.append(
            {
                "target": target.id,
                "rule_type": rule.split("/")[0],
                "rule": rule.split("/", maxsplit=1)[1],
                "expires": int(time.time() + duration) if duration else 0,
                "entity_name": get_display_name(target),
                "entity_url": utils.get_entity_url(target),
            }
        )
        self._reload_rights(force=True)

    def remove_rules(self, target_type: str, target_id: int) -> bool:
        """
        Removes all targeted security rules for the given target

        :param target_type: "user" or "chat"
        :param target_id: target entity ID
        :return: True if any rules were removed
        """
        match target_type:
            case "user":
                target_list = self.tsec_user
            case "chat":
                target_list = self.tsec_chat
            case _:
                return False

        any_ = False
        for rule in target_list.copy():
            if rule["target"] == target_id:
                target_list.remove(rule)
                any_ = True

        if any_:
            self._reload_rights(force=True)

        return any_

    def remove_rule(self, target_type: str, target_id: int, rule_cont: str) -> bool:
        """
        Removes targeted security rules for the given target

        :param target_type: "user" or "chat"
        :param target_id: target entity ID
        :param rule_cont: rule name (module or command)
        :return: True if any rules were removed
        """
        match target_type:
            case "user":
                target_list = self.tsec_user
            case "chat":
                target_list = self.tsec_chat
            case _:
                return False

        any_ = False
        for rule in target_list.copy():
            if rule["target"] == target_id and rule["rule"] == rule_cont:
                target_list.remove(rule)
                any_ = True

        if any_:
            self._reload_rights(force=True)

        return any_

    def get_flags(self, func: Command | int) -> int:
        """
        Gets the security flags for the given function

        :param func: function or flags
        :return: security flags
        """

        if isinstance(func, int):
            config = func
        else:
            target = self._unwrap_callable(func)
            mod_name = getattr(target, "__module__", None)
            func_name = getattr(target, "__name__", None)
            default_flags = getattr(
                func, "security", getattr(target, "security", self._default)
            )
            # Return masks there so user don't need to reboot
            # every time he changes permissions. It doesn't
            # decrease security at all, bc user anyway can
            # access this attribute
            if mod_name and func_name:
                config = self._db.get_nocopy(__name__, "masks", {}).get(
                    f"{mod_name}.{func_name}",
                    default_flags,
                )
            else:
                config = default_flags

        if config & ~ALL and not config & EVERYONE:
            logger.error("Security config contains unknown bits")
            return False

        return config & self._db.get_nocopy(
            __name__, "bounding_mask", DEFAULT_PERMISSIONS
        )

    def _check_tsec_inline(
        self,
        user_id: int,
        command: str | None,
        func: Command | None = None,
    ) -> bool:
        """
        Checks if user is permitted to execute certain inline command

        :param user_id: user ID
        :param command: command name
        :param func: inline handler callable if available
        :return: True if permitted, False otherwise
        """
        cmd_lower = (
            command.strip().lower()
            if isinstance(command, str) and command.strip()
            else None
        )
        module_names: set[str] = set()
        if callable(func):
            module_names.update(self._handler_module_names(func))
        elif cmd_lower:
            loader = getattr(self._client, "loader", None)
            inline_handlers = getattr(loader, "inline_handlers", None)
            if isinstance(inline_handlers, dict):
                handler = inline_handlers.get(cmd_lower)
                if handler is not None:
                    module_names.update(self._handler_module_names(handler))

        if cmd_lower is None and not module_names:
            return False

        now = time.time()

        def _matches(rule: dict) -> bool:
            if self._is_rule_expired(rule, now):
                return False
            rule_val = rule.get("rule")
            if not isinstance(rule_val, str):
                return False
            rule_lower = rule_val.lower()
            rule_type = rule.get("rule_type")
            return (
                rule_type == "inline"
                and cmd_lower is not None
                and rule_lower == cmd_lower
            ) or (rule_type == "module" and rule_lower in module_names)

        for info in self._sgroups.values():
            if user_id in info.users:
                for permission in info.permissions:
                    if _matches(permission):
                        return True

        for rule in self._tsec_user:
            if rule["target"] == user_id and _matches(rule):
                return True

        return False

    def check_tsec(
        self,
        user_id: int,
        command: str,
        func: Command | None = None,
    ) -> bool:
        if not command:
            return False

        now = time.time()
        effective_cmd, resolved_handlers = self._resolve_command_target(command)
        if not effective_cmd:
            return False

        handlers = [func] if func is not None else resolved_handlers

        module_names: set[str] = set()
        for handler in handlers:
            module_names.update(self._handler_module_names(handler))

        for info in self._sgroups.values():
            if user_id in info.users:
                for permission in info.permissions:
                    if self._is_rule_expired(permission, now):
                        continue
                    rule_val = permission.get("rule")
                    if not isinstance(rule_val, str):
                        continue
                    rule_lower = rule_val.lower()
                    rule_type = permission.get("rule_type")
                    if (
                        rule_type == "command"
                        and rule_lower == effective_cmd
                        or rule_type == "module"
                        and rule_lower in module_names
                    ):
                        return True

        for info in self._tsec_user:
            if info["target"] == user_id:
                if self._is_rule_expired(info, now):
                    continue
                rule_val = info.get("rule")
                if not isinstance(rule_val, str):
                    continue
                rule_lower = rule_val.lower()
                rule_type = info.get("rule_type")
                if (
                    rule_type == "command"
                    and rule_lower == effective_cmd
                    or rule_type == "module"
                    and rule_lower in module_names
                ):
                    return True

        return False

    async def resolve_channel_editor(self, message: Message) -> int | None:
        """Resolve and cache the admin user_id for a broadcast channel edit."""
        chat_id = utils.get_chat_id(message)
        edit_date = message.edit_date
        edit_ts = (
            edit_date.timestamp() if hasattr(edit_date, "timestamp") else edit_date
        )
        cache_key = (chat_id, message.id, edit_ts)

        cache = getattr(self, "_channel_edit_cache", None)
        if cache is None:
            cache = collections.OrderedDict()
            self._channel_edit_cache = cache

        now = time.monotonic()
        cached = cache.get(cache_key)
        if cached is not None:
            expires_at, editor_id = cached
            if now < expires_at:
                return editor_id
            del cache[cache_key]

        editor_id = await _resolve_channel_editor_uncached(
            self._client, chat_id, message.id
        )

        now = time.monotonic()
        ttl = (
            _CHANNEL_EDIT_NEGATIVE_CACHE_TTL
            if editor_id is None
            else _CHANNEL_EDIT_CACHE_TTL
        )
        while cache and (
            len(cache) >= _CHANNEL_EDIT_CACHE_MAX
            or next(iter(cache.values()))[0] <= now
        ):
            cache.popitem(last=False)
        cache[cache_key] = (now + ttl, editor_id)
        return editor_id

    async def check(
        self,
        message: Message | None,
        func: Command | int,
        user_id: int | None = None,
        inline_cmd: str | None = None,
        *,
        usernames: set[str] | None = None,
    ) -> bool:
        """
        Checks if message sender is permitted to execute certain function

        :param message: Message to check or None if you manually pass user_id
        :param func: function or flags
        :param user_id: user ID
        :param inline_cmd: Inline command name if it's inline query
        :return: True if permitted, False otherwise
        """

        self._reload_rights()

        if not (config := self.get_flags(func)):
            return False

        if not user_id:
            user_id = message.sender_id

        if not user_id:
            user_id = message.peer_id

        is_channel = False

        if (
            message
            and message.is_channel
            and not message.is_group
            and message.edit_date
        ):
            is_channel = True
            editor_id = await self.resolve_channel_editor(message)
            if editor_id is None:
                return False
            user_id = editor_id

        if (
            user_id == self._client.tg_id
            or getattr(message, "out", False)
            and not is_channel
        ):
            return True

        logger.debug("Checking security match for %s", config)

        if config & SUDO or config & SUPPORT:
            if not self._last_warning or time.time() - self._last_warning > 60 * 60:
                import warnings

                warnings.warn(
                    (
                        "You are using module containing SUDO or SUPPORT security"
                        " groups, which are deprecated. It might behave strangely"
                    ),
                    DeprecationWarning,
                )
                self._last_warning = time.time()

        f_group_owner = config & GROUP_OWNER
        f_group_admin_add_admins = config & GROUP_ADMIN_ADD_ADMINS
        f_group_admin_change_info = config & GROUP_ADMIN_CHANGE_INFO
        f_group_admin_ban_users = config & GROUP_ADMIN_BAN_USERS
        f_group_admin_delete_messages = config & GROUP_ADMIN_DELETE_MESSAGES
        f_group_admin_pin_messages = config & GROUP_ADMIN_PIN_MESSAGES
        f_group_admin_invite_users = config & GROUP_ADMIN_INVITE_USERS
        f_group_admin = config & GROUP_ADMIN
        f_group_member = config & GROUP_MEMBER
        f_pm = config & PM

        f_group_admin_any = (
            f_group_admin_add_admins
            or f_group_admin_change_info
            or f_group_admin_ban_users
            or f_group_admin_delete_messages
            or f_group_admin_pin_messages
            or f_group_admin_invite_users
            or f_group_admin
        )

        if user_id in self._owner:
            return True

        if user_id in self._db.get_nocopy(main.__name__, "blacklist_users", []):
            return False

        if message is None:  # In case of checking inline query security map
            return self._check_tsec_inline(
                user_id,
                inline_cmd,
                func=func if callable(func) else None,
            ) or bool(config & EVERYONE)

        try:
            chat = utils.get_chat_id(message)
        except Exception:
            chat = None

        try:
            cmd = self._extract_command(message, user_id=user_id, usernames=usernames)
        except Exception:
            cmd = ""

        if callable(func):
            command_lower, _ = (
                self._resolve_command_target(cmd) if cmd else (None, [])
            )
            command = command_lower
            module_names = self._handler_module_names(func)
            now = time.time()

            # These loops contain no awaits: in the single-threaded event
            # loop nothing can mutate the structures mid-iteration (all
            # mutations happen in _reload_rights/add_rule/remove_rules,
            # which own their own copies). Iterating the live structures
            # used to copy them on every security check
            for info in self._sgroups.values():
                if user_id in info.users:
                    for permission in info.permissions:
                        if self._is_rule_expired(permission, now):
                            continue
                        rule_val = permission.get("rule")
                        if not isinstance(rule_val, str):
                            continue
                        rule_lower = rule_val.lower()
                        if (
                            permission.get("rule_type") == "command"
                            and command_lower is not None
                            and rule_lower == command_lower
                        ):
                            logger.debug("sgroup match for %s", command)
                            return True

                        if (
                            permission.get("rule_type") == "module"
                            and rule_lower in module_names
                        ):
                            logger.debug(
                                "sgroup match for %s", rule_val
                            )
                            return True

            for info in self._tsec_user:
                if info["target"] == user_id:
                    if self._is_rule_expired(info, now):
                        continue
                    rule_val = info.get("rule")
                    if not isinstance(rule_val, str):
                        continue
                    rule_lower = rule_val.lower()
                    if (
                        info.get("rule_type") == "command"
                        and command_lower is not None
                        and rule_lower == command_lower
                    ):
                        logger.debug("tsec match for user %s", command)
                        return True

                    if (
                        info.get("rule_type") == "module"
                        and rule_lower in module_names
                    ):
                        logger.debug(
                            "tsec match for user %s",
                            rule_val,
                        )
                        return True

            if chat:
                for info in self._tsec_chat:
                    if info["target"] == chat:
                        if self._is_rule_expired(info, now):
                            continue
                        rule_val = info.get("rule")
                        if not isinstance(rule_val, str):
                            continue
                        rule_lower = rule_val.lower()
                        if (
                            info.get("rule_type") == "command"
                            and command_lower is not None
                            and rule_lower == command_lower
                        ):
                            logger.debug("tsec match for %s", command)
                            return True

                        if (
                            info.get("rule_type") == "module"
                            and rule_lower in module_names
                        ):
                            logger.debug(
                                "tsec match for %s",
                                rule_val,
                            )
                            return True

        if f_group_member and message.is_group or f_pm and message.is_private:
            return True

        if message.is_channel:
            if not message.is_group:
                chat_id = utils.get_chat_id(message)
                if (
                    chat_id in self._cache
                    and self._cache[chat_id]["exp"] >= time.time()
                ):
                    chat = self._cache[chat_id]["chat"]
                else:
                    chat = await message.get_chat()
                    self._cache[chat_id] = {"chat": chat, "exp": time.time() + 5 * 60}

                if (
                    not chat.creator
                    and not chat.admin_rights
                    or not chat.creator
                    and not chat.admin_rights.post_messages
                ):
                    return False

                if self._any_admin and f_group_admin_any or f_group_admin:
                    return True
            elif f_group_admin_any or f_group_owner:
                chat_id = utils.get_chat_id(message)
                cache_obj = f"{chat_id}/{user_id}"
                if (
                    cache_obj in self._cache
                    and self._cache[cache_obj]["exp"] >= time.time()
                ):
                    participant = self._cache[cache_obj]["user"]
                else:
                    participant = await message.client.get_permissions(
                        message.peer_id,
                        user_id,
                    )
                    self._cache[cache_obj] = {
                        "user": participant,
                        "exp": time.time() + 5 * 60,
                    }

                if (
                    participant.is_creator
                    or participant.is_admin
                    and (
                        self._any_admin
                        and f_group_admin_any
                        or f_group_admin
                        or f_group_admin_add_admins
                        and participant.add_admins
                        or f_group_admin_change_info
                        and participant.change_info
                        or f_group_admin_ban_users
                        and participant.ban_users
                        or f_group_admin_delete_messages
                        and participant.delete_messages
                        or f_group_admin_pin_messages
                        and participant.pin_messages
                        or f_group_admin_invite_users
                        and participant.invite_users
                    )
                ):
                    return True
            return False

        if message.is_group and (f_group_admin_any or f_group_owner):
            chat_id = utils.get_chat_id(message)
            cache_obj = f"{chat_id}/{user_id}"

            if (
                cache_obj in self._cache
                and self._cache[cache_obj]["exp"] >= time.time()
            ):
                participant = self._cache[cache_obj]["user"]
            else:
                full_chat = await message.client(GetFullChatRequest(message.chat_id))
                participants = full_chat.full_chat.participants.participants
                participant = next(
                    (
                        possible_participant
                        for possible_participant in participants
                        if possible_participant.user_id == message.sender_id
                    ),
                    None,
                )
                self._cache[cache_obj] = {
                    "user": participant,
                    "exp": time.time() + 5 * 60,
                }

            if not participant:
                return

            if (
                isinstance(participant, ChatParticipantCreator)
                or isinstance(participant, ChatParticipantAdmin)
                and f_group_admin_any
            ):
                return True

        return False

    _check = check  # Legacy
