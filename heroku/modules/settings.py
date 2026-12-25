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

import getpass

import herokutl
from herokutl.extensions.html import CUSTOM_EMOJIS
from herokutl.tl.types import Message, User

from .. import loader, main, utils, version
from ..inline.types import InlineCall


@loader.tds
class CoreMod(loader.Module):
    """Control core userbot settings"""

    strings = {"name": "Settings"}

    def __init__(self):
        self.config = loader.ModuleConfig(
            loader.ConfigValue(
                "allow_nonstandart_prefixes",
                False,
                "Allow non-standard prefixes like premium emojis or multi-symbol prefixes",
                validator=loader.validators.Boolean(),
            ),
            loader.ConfigValue(
                "alias_emoji",
                "<tg-emoji emoji-id=4974259868996207180>▪️</tg-emoji>",
                "just emoji in .aliases",
            ),
            loader.ConfigValue(
                "rich_mode",
                True,
                lambda: self.strings["_cfg_rich_mode"],
                validator=loader.validators.Boolean(),
            ),
            loader.ConfigValue(
                "keep_message_state",
                True,
                lambda: self.strings["_cfg_keep_message_state"],
                validator=loader.validators.Boolean(),
            ),
        )

    async def client_ready(self):
        self._markup = lambda: [
            {
                "text": "Installation guide",
                "url": f"{version.REPO_URL}/blob/{version.DEFAULT_BRANCH}/README_RU.md",
            }
        ]

    async def blacklistcommon(self, message: Message, cmd: str):
        args = utils.get_args(message)

        if len(args) > 2:
            await utils.answer(
                message,
                self.strings["too_many_args"].format(
                    prefix=utils.escape_html(self.get_prefix()), cmd=cmd
                ),
            )
            return None

        chatid = None
        module = None

        if args:
            try:
                chatid = herokutl.utils.resolve_id(int(args[0]))[0]
            except ValueError:
                if len(args) == 2:
                    await utils.answer(
                        message,
                        self.strings["too_many_args"].format(
                            prefix=utils.escape_html(self.get_prefix()), cmd=cmd
                        ),
                    )
                    return None
                module = args[0]

        if len(args) == 2:
            module = args[1]

        if chatid is None:
            chatid = utils.get_chat_id(message)

        if not module:
            return chatid, chatid, None

        mod_inst = self.allmodules.lookup(module)
        if not isinstance(mod_inst, loader.Module):
            await utils.answer(
                message, self.strings["mod404"].format(utils.escape_html(module))
            )
            return None

        return (
            f"{chatid}.{mod_inst.__class__.__module__}",
            chatid,
            mod_inst.__class__.__name__,
        )

    @loader.command(
        alias="heroku",
        ru_doc="Информация о ratko userbot",
        en_doc="Information about ratko userbot",
        ua_doc="Інформація про ratko userbot",
        de_doc="Informationen über ratko userbot",
    )
    async def ratkocmd(self, message: Message):
        git_hash = utils.get_git_hash()
        build = f"#{git_hash[:7]}" if git_hash else "Unknown"

        if self.config["rich_mode"]:
            rich_message = self.strings["rich_ratko_message"].format(
                platform=(
                    utils.get_platform_emoji()
                    if self._client.heroku_me.premium and CUSTOM_EMOJIS
                    else "☃️"
                ),
                version=".".join(map(str, version.__version__)),
                build=build,
                htl_version=herokutl.__version__,
                layer=herokutl.tl.alltlobjects.LAYER,
                current_user=getpass.getuser(),
                banner_url="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
            )
            await utils.answer(
                message,
                rich_message=rich_message,
                reply_to=getattr(message, "reply_to_msg_id", None),
            )
            return

        await utils.answer(
            message,
            self.strings["ratko"].format(
                (
                    utils.get_platform_emoji()
                    if self._client.heroku_me.premium and CUSTOM_EMOJIS
                    else "☃️ <b>ratko userbot</b>"
                ),
                *version.__version__,
                build,
            ),
            file="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
            reply_to=getattr(message, "reply_to_msg_id", None),
        )

    @loader.command()
    async def blacklist(self, message: Message):
        if not (result := await self.blacklistcommon(message, "blacklist")):
            return

        key, chatid, module = result

        self._db.set(
            main.__name__,
            "blacklist_chats",
            self._db.get(main.__name__, "blacklist_chats", []) + [key],
        )

        await utils.answer(
            message,
            (
                self.strings["blacklisted_module"].format(module=module, chat=chatid)
                if module
                else self.strings["blacklisted"].format(chatid)
            ),
        )

    @loader.command()
    async def unblacklist(self, message: Message):
        if not (result := await self.blacklistcommon(message, "unblacklist")):
            return

        key, chatid, module = result

        self._db.set(
            main.__name__,
            "blacklist_chats",
            list(
                set(self._db.get(main.__name__, "blacklist_chats", []))
                - {key, str(key)}
            ),
        )

        await utils.answer(
            message,
            (
                self.strings["unblacklisted_module"].format(module=module, chat=chatid)
                if module
                else self.strings["unblacklisted"].format(chatid)
            ),
        )

    async def getuser(self, message: Message):
        try:
            return int(utils.get_args(message)[0])
        except ValueError:
            return False
        except IndexError:
            if reply := await message.get_reply_message():
                return reply.sender_id

            return message.to_id.user_id if message.is_private else False

    @loader.command()
    async def blacklistuser(self, message: Message):
        if not (user := await self.getuser(message)):
            await utils.answer(message, self.strings["who_to_blacklist"])
            return

        self._db.set(
            main.__name__,
            "blacklist_users",
            self._db.get(main.__name__, "blacklist_users", []) + [user],
        )

        await utils.answer(message, self.strings["user_blacklisted"].format(user))

    @loader.command()
    async def unblacklistuser(self, message: Message):
        if not (user := await self.getuser(message)):
            await utils.answer(message, self.strings["who_to_unblacklist"])
            return

        self._db.set(
            main.__name__,
            "blacklist_users",
            list(set(self._db.get(main.__name__, "blacklist_users", [])) - {user}),
        )

        await utils.answer(
            message,
            self.strings["user_unblacklisted"].format(user),
        )

    @loader.command()
    async def setprefix(self, message: Message):
        """<prefix ...> [@owner] or --user <ID> <prefix ...> — Set personal prefixes."""
        args = utils.get_args(message)
        if not isinstance(args, list):
            return await utils.answer(message, self.strings["what_prefix"])
        target = getattr(message, "sender_id", None) or self.tg_id
        if "--user" in args:
            index = args.index("--user")
            if index + 1 >= len(args):
                return await utils.answer(message, self.strings["what_prefix"])
            target = args[index + 1]
            del args[index : index + 2]
        elif len(args) > 1 and (
            (args[-1].startswith("@") and len(args[-1]) > 1)
            or (args[-1].isdigit() and len(args[-1]) >= 5)
        ):
            target = args.pop()
        if not args:
            return await utils.answer(message, self.strings["what_prefix"])
        if any(
            not p
            or p == "s"
            or any(c.isspace() for c in p)
            or (len(p) != 1 and not self.config.get("allow_nonstandart_prefixes"))
            for p in args
        ):
            return await utils.answer(message, self.strings["prefix_incorrect"])
        prefixes = utils.normalize_prefixes(args)
        target = int(target) if str(target).isdigit() else target
        try:
            entity = await self.client.get_entity(target)
        except Exception:
            return await utils.answer(
                message, self.strings["invalid_id_or_username"]
            )
        if not isinstance(entity, User):
            return await utils.answer(
                message, self.strings["not_a_user"].format(target)
            )
        oldprefixes = utils.user_prefixes(
            self._db, main.__name__, entity.id, self.tg_id
        )
        if entity.id != self.tg_id:
            security = self._client.dispatcher.security
            allowed = set(security.owner)
            allowed.update(
                u for g in security._sgroups.values() for u in g.users
            )
            allowed.update(
                rule["target"] for rule in security._tsec_user
            )
            if entity.id not in allowed:
                return await utils.answer(
                    message, self.strings["id_not_found_scgroup"]
                )
            personal = dict(self._db.get(main.__name__, "command_prefixes", {}))
            personal[str(entity.id)] = (
                prefixes[0] if len(prefixes) == 1 else prefixes
            )
            self._db.set(main.__name__, "command_prefixes", personal)
        else:
            self._db.set(main.__name__, "command_prefix", prefixes[0])
            self._db.set(main.__name__, "command_prefix_aliases", prefixes[1:])
        await utils.answer(
            message,
            self.strings[
                "prefix_set" if entity.id == self.tg_id else "entity_prefix_set"
            ].format(
                "<tg-emoji emoji-id=5197474765387864959>👍</tg-emoji>",
                entity_name=utils.escape_html(entity.first_name),
                entity_id=entity.id,
                newprefix=utils.escape_html(utils.format_prefixes(prefixes)),
                oldprefix=utils.escape_html(" ".join(oldprefixes)),
            ),
        )

    @loader.command()
    async def aliases(self, message: Message):
        await utils.answer(
            message,
            self.strings["aliases"]
            + "<blockquote expandable>"
            + "\n".join(
                [
                    (self.config["alias_emoji"] + f" <code>{i}</code> &lt;- {y}")
                    for i, y in self.allmodules.aliases.items()
                ]
            )
            + "</blockquote>",
        )

    @loader.command()
    async def addalias(self, message: Message):

        args_raw = utils.get_args_raw(message)
        if not args_raw:
            await utils.answer(message, self.strings["alias_args"])
            return

        alias_lines = []
        for line in args_raw.splitlines():
            line = line.strip()
            if not line:
                continue

            if "," in line:
                parts = [part.strip() for part in line.split(",")]
                last = parts[-1].split(maxsplit=1)
                if len(last) < 2:
                    await utils.answer(message, self.strings["alias_args"])
                    return

                aliases = [part.lower() for part in parts[:-1] if part]
                aliases.append(last[0].lower())
                command = last[1]
            else:
                args = line.split(maxsplit=1)
                if len(args) < 2:
                    await utils.answer(message, self.strings["alias_args"])
                    return

                aliases = [args[0].lower()]
                command = args[1]

            command_parts = command.split(maxsplit=1)
            if not command_parts:
                await utils.answer(message, self.strings["alias_args"])
                return
            cmd = command_parts[0].lower()
            rest = command_parts[1] if len(command_parts) > 1 else None

            if cmd not in self.allmodules.commands:
                await utils.answer(
                    message,
                    self.strings["no_command"].format(utils.escape_html(cmd)),
                )
                return

            alias_lines.append((aliases, cmd, rest))

        if not alias_lines:
            await utils.answer(message, self.strings["alias_args"])
            return

        added_lines = []
        skipped_lines = []
        planned_aliases = {}
        planned_ops = []

        for aliases, cmd, rest in alias_lines:
            target = f"{cmd} {rest}" if rest else cmd
            added_aliases = []

            for alias in aliases:
                alias = alias.lower().strip()
                if not alias:
                    await utils.answer(message, self.strings["alias_args"])
                    return

                if alias in self.allmodules.aliases:
                    skipped_lines.append(
                        self.strings["alias_exists"].format(
                            alias=utils.escape_html(alias),
                            command=utils.escape_html(self.allmodules.aliases[alias]),
                        )
                    )
                    continue

                if alias in planned_aliases:
                    skipped_lines.append(
                        self.strings["alias_exists"].format(
                            alias=utils.escape_html(alias),
                            command=utils.escape_html(planned_aliases[alias]),
                        )
                    )
                    continue

                planned_aliases[alias] = target
                planned_ops.append((alias, cmd, rest, target))
                added_aliases.append(alias)

            if added_aliases:
                added_lines.append((added_aliases, target))

        stored_aliases = {**self.get("aliases", {})}
        applied_aliases = []
        for alias, cmd, rest, target in planned_ops:
            if not self.allmodules.add_alias(alias, cmd, rest):
                for rollback_alias in applied_aliases:
                    self.allmodules.remove_alias(rollback_alias)
                await utils.answer(
                    message,
                    self.strings["no_command"].format(utils.escape_html(cmd)),
                )
                return

            applied_aliases.append(alias)
            for existing_key in [
                key
                for key in stored_aliases
                if isinstance(key, str) and key.lower().strip() == alias and key != alias
            ]:
                stored_aliases.pop(existing_key, None)
            stored_aliases[alias] = target

        if added_lines:
            self.set("aliases", stored_aliases)

        if len(added_lines) == 1 and len(added_lines[0][0]) == 1 and not skipped_lines:
            await utils.answer(
                message,
                self.strings["alias_created"].format(
                    utils.escape_html(added_lines[0][0][0])
                ),
            )
            return

        added_count = sum(len(aliases) for aliases, _ in added_lines)
        response = []

        if added_lines:
            response.append(
                self.strings["aliases_created"].format(
                    count=added_count,
                    aliases="\n".join(
                        self.strings["aliases_created_line"].format(
                            aliases=utils.escape_html(", ".join(aliases)),
                            command=utils.escape_html(target),
                        )
                        for aliases, target in added_lines
                    ),
                )
            )

        response.extend(skipped_lines)

        await utils.answer(message, "\n\n".join(response))

    @loader.command()
    async def delalias(self, message: Message):
        args_raw = utils.get_args_raw(message)

        if not args_raw:
            await utils.answer(message, self.strings["delalias_args"])
            return

        if args_raw.strip() in {"-c", "--clear"}:
            self.allmodules.aliases.clear()
            self.set("aliases", {})
            await utils.answer(message, self.strings["aliases_cleared"])
            return

        aliases = []
        seen_aliases = set()
        for line in args_raw.splitlines():
            for alias in line.split(","):
                alias = alias.lower().strip()
                if alias and alias not in seen_aliases:
                    aliases.append(alias)
                    seen_aliases.add(alias)

        if not aliases:
            await utils.answer(message, self.strings["delalias_args"])
            return

        current = dict(self.get("aliases", {}))
        removed_aliases = []
        missed_aliases = []

        for alias in aliases:
            removed_from_mem = self.allmodules.remove_alias(alias)
            matching_keys = [
                key
                for key in current
                if isinstance(key, str) and key.lower().strip() == alias
            ]
            for key in matching_keys:
                current.pop(key, None)

            if not removed_from_mem and not matching_keys:
                missed_aliases.append(alias)
                continue

            removed_aliases.append(alias)

        if removed_aliases:
            self.set("aliases", current)

        if len(removed_aliases) == 1 and not missed_aliases:
            await utils.answer(
                message,
                self.strings["alias_removed"].format(
                    utils.escape_html(removed_aliases[0])
                ),
            )
            return

        response = []
        if removed_aliases:
            response.append(
                self.strings["aliases_removed"].format(
                    count=len(removed_aliases),
                    aliases=utils.escape_html(", ".join(removed_aliases)),
                )
            )

        response.extend(
            self.strings["no_alias"].format(utils.escape_html(alias))
            for alias in missed_aliases
        )

        await utils.answer(
            message,
            "\n\n".join(response),
        )

    @loader.command()
    async def cleardb(self, message: Message):
        await self.inline.form(
            self.strings["confirm_cleardb"],
            message,
            reply_markup=[
                {
                    "text": self.strings["cleardb_confirm"],
                    "callback": self._inline__cleardb,
                },
                {
                    "text": self.strings["cancel"],
                    "action": "close",
                },
            ],
        )

    async def _inline__cleardb(self, call: InlineCall):
        self._db.clear()
        self._db.save()
        await utils.answer(call, self.strings["db_cleared"])

    @loader.command()
    async def clearmodule(self, message: Message):
        """Clear all DB entries for module: clearmodule <module>"""
        args = utils.get_args(message)
        if not args:
            return await utils.answer(message, self.strings["wrong_usage_cmc"])

        mod_arg = args[0]
        mod_inst = self.allmodules.lookup(mod_arg)
        if mod_inst:
            module_key = mod_inst.__class__.__name__
        else:
            module_key = mod_arg

        if module_key in self._db:
            try:
                del self._db[module_key]
                self._db.save()
            except Exception:
                pass

        await utils.answer(message, self.strings["cmc_done"].format(mod_arg))

    async def installationcmd(self, message: Message):
        """| Guide of installation"""
        await self.inline.form(
            "<b>Use the maintained Ratko installation guide.</b>",
            message,
            reply_markup=self._markup(),
            photo="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
        )
