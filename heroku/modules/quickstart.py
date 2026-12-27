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
import logging
import re

from .. import loader, translations, utils
from ..inline.types import BotInlineCall

logger = logging.getLogger(__name__)


def _without_links(text: str) -> str:
    return re.sub(r'<a href="[^"]+">(.*?)</a>', r"\1", text)


@loader.tds
class Quickstart(loader.Module):
    """Notifies user about userbot installation"""

    strings = {"name": "Quickstart"}

    async def client_ready(self):
        self.text = lambda: _without_links(
            self.strings["base"].format(
                utils.get_platform_emoji()
                if self.client.heroku_me.premium is True
                else "Ratko"
            ),
        )

        try:
            content_channel = await self.db.ensure_content_channel()

            if not content_channel:
                raise RuntimeError("Failed to get or create content channel!")

            forum_entity = None
            existing_forum_id = self.db.get("heroku.forums", "forum_id", None)

            if existing_forum_id:
                if existing_forum_id == getattr(content_channel, "id", None):
                    forum_entity = content_channel
                else:
                    try:
                        forum_entity = await self.client.get_entity(existing_forum_id)
                    except Exception:
                        forum_entity = None

            if not forum_entity:
                try:
                    if not (
                        hasattr(content_channel, "forum") or not content_channel.forum
                    ):
                        from herokutl.tl.functions.channels import ToggleForumRequest

                        try:
                            await self.client(
                                ToggleForumRequest(
                                    channel=content_channel,
                                    enabled=True,
                                )
                            )
                        except Exception as e:
                            logger.debug(
                                f"Channel might already be a forum or conversion failed: {e}"
                            )

                    forum_entity = content_channel
                    self.db.set("heroku.forums", "forum_id", int(content_channel.id))
                except Exception:
                    forum_entity = content_channel

            required_topics = [
                (
                    "Assets",
                    "Your Ratko assets will be stored here",
                    5877307202888273539,
                ),
                (
                    "Backups",
                    "Your Ratko backups will be stored here",
                    5877307202888273539,
                ),
            ]

            target_peer = forum_entity or content_channel

            async def _ensure_topic(
                topic_title: str, topic_desc: str, emoji_id: int
            ) -> None:
                try:
                    await utils.asset_forum_topic(
                        client=self.client,
                        db=self.db,
                        peer=target_peer,
                        title=topic_title,
                        description=topic_desc,
                        icon_emoji_id=emoji_id,
                    )
                    logger.debug(f"Created or verified topic '{topic_title}'")
                except Exception:
                    logger.exception(f"Failed to create/verify topic '{topic_title}'")

            await asyncio.gather(
                *(
                    _ensure_topic(topic_title, topic_desc, emoji_id)
                    for topic_title, topic_desc, emoji_id in required_topics
                )
            )

            if self.inline.init_complete and self.inline.bot:
                await utils.invite_inline_bot(self.client, content_channel)

        except Exception:
            logger.exception(
                "Can't find and/or create content channel\n"
                "This may cause several consequences, such as:\n"
                "- Non working inline-logs, backups, assets features\n"
                "- This error will occur every restart\n\n"
                "You can try solving this by leaving some channels/groups"
            )

        if not self.inline.init_complete or not self.inline.bot:
            return

        self.mark = lambda: utils.chunks(
            [
                {
                    "text": self.strings.get("language", lang),
                    "data": f"heroku/lang/{lang}",
                }
                for lang in translations.SUPPORTED_LANGUAGES
            ],
            3,
        )

        if self.get("no_msg"):
            return

        await self.inline.bot.send_message(
            self._client.tg_id,
            self.text(),
            reply_markup=self.inline.generate_markup(self.mark()),
            disable_web_page_preview=True,
        )

        self.set("no_msg", True)

    @loader.callback_handler()
    async def lang(self, call: BotInlineCall):
        if not call.data.startswith("heroku/lang/"):
            return

        lang = call.data.split("/")[2]

        self._db.set(translations.__name__, "lang", lang)
        await self.allmodules.reload_translations()

        await self.inline.bot(call.answer(self.strings["language_saved"]))
        await call.edit(text=self.text(), reply_markup=self.mark())
