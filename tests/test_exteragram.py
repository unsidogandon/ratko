import html
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

import heroku.main  # noqa: F401
import herokutl
from herokutl.extensions import html as html_parser
from herokutl.extensions import markdown as markdown_parser
from herokutl.tl.custom.message import Message
from herokutl.tl.types import (
    InputPeerUser,
    MessageEntityBold,
    MessageEntityTextUrl,
    PeerUser,
)

from heroku.dispatcher import CommandDispatcher
from heroku.inline.tl import TelethonBot
from heroku.inline.utils import Utils as InlineUtils
from heroku.tl_cache import CustomTelegramClient
from heroku.utils import messages as message_utils
from heroku.utils.messages import (
    _emoji_links_target,
    replace_tg_emoji_tags,
    should_replace_tg_emoji_tags,
)


class FakeDatabase:
    def __init__(self, enabled=True):
        self.enabled = enabled

    def get(self, owner, key, default=None):
        if (owner, key) == ("HerokuSettingsMod", "exteragram_emoji"):
            return self.enabled
        return default


class FakeClient:
    def __init__(self, *, premium=False, enabled=True):
        self.heroku_me = type("Me", (), {"premium": premium})()
        self.loader = type("Loader", (), {"db": FakeDatabase(enabled)})()


class ExteraGramEmojiTest(unittest.TestCase):
    def test_non_premium_tags_become_tg_emoji_links(self):
        text = (
            '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji> '
            "<emoji document_id='4974508259839836856'>bullet</emoji>"
        )

        self.assertEqual(
            replace_tg_emoji_tags(text, FakeClient()),
            '<a href="tg://emoji?id=5471950641918121951">moon</a> '
            '<a href="tg://emoji?id=4974508259839836856">bullet</a>',
        )

    def test_premium_accounts_keep_native_tags(self):
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        self.assertEqual(
            replace_tg_emoji_tags(text, FakeClient(premium=True)),
            text,
        )

    def test_disabled_setting_keeps_native_tags(self):
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        self.assertEqual(
            replace_tg_emoji_tags(text, FakeClient(enabled=False)),
            text,
        )

    def test_inline_sanitizer_keeps_link_fallback_for_non_premium(self):
        inline = object.__new__(InlineUtils)
        inline._client = FakeClient()
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        self.assertEqual(
            inline.sanitise_text(text),
            '<a href="tg://emoji?id=5471950641918121951">moon</a>',
        )

    def test_inline_sanitizer_preserves_premium_pre_edit_tags(self):
        inline = object.__new__(InlineUtils)
        inline._client = FakeClient(premium=True)
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        self.assertEqual(inline.sanitise_text(text), text)

    def test_client_transform_recurses_through_message_sequences(self):
        fake = FakeClient()
        client = object.__new__(CustomTelegramClient)
        client.heroku_me = fake.heroku_me
        client.loader = fake.loader
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        link = '<a href="tg://emoji?id=5471950641918121951">moon</a>'
        self.assertEqual(
            client._exteragram_transform((text, [text])),
            (link, [link]),
        )

    def test_inline_bot_uses_owner_emoji_settings(self):
        owner = FakeClient()
        bot = TelethonBot(object(), owner)
        text = '<tg-emoji emoji-id="5471950641918121951">moon</tg-emoji>'
        self.assertEqual(
            bot._emoji_text(text),
            '<a href="tg://emoji?id=5471950641918121951">moon</a>',
        )


class EmojiLinksTargetTest(unittest.TestCase):
    def test_inline_objects_use_their_managers_client(self):
        client = FakeClient()
        inline = SimpleNamespace(
            inline_manager=SimpleNamespace(_client=client)
        )
        self.assertIs(_emoji_links_target(inline), client)

    def test_clients_and_plain_objects_resolve_to_themselves(self):
        client = FakeClient()
        self.assertIs(_emoji_links_target(client), client)
        message_like = SimpleNamespace(client=client)
        self.assertIs(_emoji_links_target(message_like), message_like)
        fallback = SimpleNamespace()
        self.assertIs(_emoji_links_target(fallback), fallback)

    def test_rich_html_uses_the_same_conversion_as_plain_text(self):
        rich = (
            "<h1>ratko</h1>"
            '<tg-emoji emoji-id="111">moon</tg-emoji>'
            "<emoji document_id='222'>alt</emoji>"
        )
        self.assertEqual(
            replace_tg_emoji_tags(rich, FakeClient()),
            "<h1>ratko</h1>"
            '<a href="tg://emoji?id=111">moon</a>'
            '<a href="tg://emoji?id=222">alt</a>',
        )
        self.assertEqual(replace_tg_emoji_tags(rich, FakeClient(premium=True)), rich)
        self.assertEqual(
            replace_tg_emoji_tags(rich, FakeClient(enabled=False)), rich
        )


def _utf16_slice(text: str, offset: int, length: int) -> str:
    encoded = text.encode("utf-16-le")
    return encoded[offset * 2 : (offset + length) * 2].decode("utf-16-le")


class ShouldReplaceTgEmojiTagsTest(unittest.TestCase):
    def test_parse_mode_and_formatting_entities_matrix(self):
        custom = lambda t: (t, [])

        self.assertTrue(should_replace_tg_emoji_tags((), default_parse_mode="html"))
        self.assertTrue(should_replace_tg_emoji_tags((), default_parse_mode="HTML"))
        self.assertTrue(should_replace_tg_emoji_tags((), default_parse_mode="htm"))
        self.assertTrue(
            should_replace_tg_emoji_tags((), default_parse_mode=html_parser)
        )

        self.assertFalse(should_replace_tg_emoji_tags((), default_parse_mode=None))
        self.assertFalse(should_replace_tg_emoji_tags((), default_parse_mode=False))
        self.assertFalse(should_replace_tg_emoji_tags((), default_parse_mode="md"))
        self.assertFalse(
            should_replace_tg_emoji_tags((), default_parse_mode=markdown_parser)
        )
        self.assertFalse(should_replace_tg_emoji_tags((), default_parse_mode=custom))

        self.assertTrue(should_replace_tg_emoji_tags("html"))
        self.assertTrue(should_replace_tg_emoji_tags("HTML", default_parse_mode="md"))
        self.assertTrue(should_replace_tg_emoji_tags("htm", default_parse_mode=None))
        self.assertTrue(
            should_replace_tg_emoji_tags(html_parser, default_parse_mode="md")
        )

        self.assertFalse(should_replace_tg_emoji_tags(None, default_parse_mode="html"))
        self.assertFalse(should_replace_tg_emoji_tags(False, default_parse_mode="html"))
        self.assertFalse(should_replace_tg_emoji_tags("md", default_parse_mode="html"))
        self.assertFalse(
            should_replace_tg_emoji_tags("markdown", default_parse_mode="html")
        )
        self.assertFalse(
            should_replace_tg_emoji_tags(markdown_parser, default_parse_mode="html")
        )
        self.assertFalse(
            should_replace_tg_emoji_tags("html5", default_parse_mode="html")
        )
        custom_parser_obj = SimpleNamespace(
            parse=lambda t: (t, []),
            unparse=lambda t, e: t,
        )
        self.assertFalse(
            should_replace_tg_emoji_tags(custom_parser_obj, default_parse_mode="html")
        )
        self.assertFalse(
            should_replace_tg_emoji_tags(custom, default_parse_mode="html")
        )

        self.assertFalse(
            should_replace_tg_emoji_tags("html", formatting_entities=[])
        )
        self.assertFalse(
            should_replace_tg_emoji_tags(
                (),
                default_parse_mode="html",
                formatting_entities=[MessageEntityBold(0, 1)],
            )
        )


class DoublePassExteraGramRegressionTest(unittest.IsolatedAsyncioTestCase):
    def _make_client(self, *, parse_mode="html", premium=False, enabled=True):
        fake = FakeClient(premium=premium, enabled=enabled)
        client = object.__new__(CustomTelegramClient)
        client.heroku_me = fake.heroku_me
        client.loader = fake.loader
        client.parse_mode = parse_mode
        return client

    def _make_message(self, client, *, out=True):
        msg = Message(
            id=42,
            peer_id=PeerUser(100),
            message=".e r.text",
            out=out,
        )
        msg._client = client
        msg._input_chat = InputPeerUser(100, 0)
        return CommandDispatcher._patch_message_emoji_methods(msg)

    async def _run_answer_and_capture(self, *, out, file=None):
        client = self._make_client(parse_mode="html", premium=False, enabled=True)
        message = self._make_message(client, out=out)

        raw_eval_output = (
            '<tg-emoji emoji-id="5784993237412351403">✅</tg-emoji> '
            "<strong>Модуль SpeedTest выгружен.</strong>"
        )
        response = (
            f"<pre><code>{html.escape(raw_eval_output)}</code></pre>\n"
            "<tg-emoji emoji-id=5134202243486057363>💫</tg-emoji> "
            "<b>Время выполнения: 0.13s</b>"
        )

        captured = {}

        async def fake_edit(self_client, entity, msg_id=None, text=None, **kwargs):
            parse_mode = kwargs.get("parse_mode", ())
            entities = kwargs.get("formatting_entities")
            if entities is None:
                text, entities = await self_client._parse_message_text(text, parse_mode)
            captured["text"] = text
            captured["entities"] = entities
            return "edited"

        async def fake_send_message(self_client, entity, text="", **kwargs):
            parse_mode = kwargs.get("parse_mode", ())
            entities = kwargs.get("formatting_entities")
            if entities is None:
                text, entities = await self_client._parse_message_text(text, parse_mode)
            captured["text"] = text
            captured["entities"] = entities
            return "sent"

        async def fake_send_file(self_client, entity, file_arg, **kwargs):
            caption = kwargs.get("caption", "")
            parse_mode = kwargs.get("parse_mode", ())
            entities = kwargs.get("formatting_entities")
            if entities is None:
                caption, entities = await self_client._parse_message_text(
                    caption, parse_mode
                )
            captured["text"] = caption
            captured["entities"] = entities
            return "sent_file"

        with (
            patch.object(herokutl.TelegramClient, "edit_message", fake_edit),
            patch.object(herokutl.TelegramClient, "send_message", fake_send_message),
            patch.object(herokutl.TelegramClient, "send_file", fake_send_file),
        ):
            extra = {"file": file} if file is not None else {}
            await message_utils.answer(message, response, **extra)

        return raw_eval_output, captured["text"], captured["entities"]

    async def test_eval_output_literal_tg_emoji_not_rewritten_or_shifted(self):
        for label, out, file_arg in (
            ("edit", True, None),
            ("respond", False, None),
            ("send_file", False, b"payload"),
        ):
            with self.subTest(path=label):
                raw_eval_output, final_text, entities = (
                    await self._run_answer_and_capture(out=out, file=file_arg)
                )
                self.assertIn(raw_eval_output, final_text)
                self.assertNotIn(
                    '<a href="tg://emoji?id=5784993237412351403">', final_text
                )

                emoji_entities = [
                    e
                    for e in entities
                    if isinstance(e, MessageEntityTextUrl)
                    and e.url == "tg://emoji?id=5134202243486057363"
                ]
                self.assertEqual(len(emoji_entities), 1)
                self.assertEqual(
                    _utf16_slice(
                        final_text, emoji_entities[0].offset, emoji_entities[0].length
                    ),
                    "💫",
                )

                bold_entities = [e for e in entities if isinstance(e, MessageEntityBold)]
                self.assertEqual(len(bold_entities), 1)
                self.assertEqual(
                    _utf16_slice(
                        final_text, bold_entities[0].offset, bold_entities[0].length
                    ),
                    "Время выполнения: 0.13s",
                )

    async def test_direct_calls_respect_parse_mode_and_formatting_entities(self):
        client = self._make_client(parse_mode="html", premium=False, enabled=True)
        message = self._make_message(client, out=True)
        raw = '<tg-emoji emoji-id="123">✅</tg-emoji>'
        converted = '<a href="tg://emoji?id=123">✅</a>'

        seen_edit = []
        seen_send = []
        seen_file = []

        async def fake_edit(self_client, *args, **kwargs):
            seen_edit.append((args, kwargs))
            return "ok"

        async def fake_send(self_client, *args, **kwargs):
            seen_send.append((args, kwargs))
            return "ok"

        async def fake_file(self_client, *args, **kwargs):
            seen_file.append((args, kwargs))
            return "ok"

        with (
            patch.object(herokutl.TelegramClient, "edit_message", fake_edit),
            patch.object(herokutl.TelegramClient, "send_message", fake_send),
            patch.object(herokutl.TelegramClient, "send_file", fake_file),
        ):
            # HTML explicit & default convert
            await message.edit(raw, parse_mode="html")
            self.assertEqual(seen_edit[-1][0][2], converted)

            await message.respond(raw, parse_mode="html")
            self.assertEqual(seen_send[-1][0][1], converted)

            await message.reply(raw, parse_mode="html")
            self.assertEqual(seen_send[-1][0][1], converted)

            await client.send_message(PeerUser(1), raw)
            self.assertEqual(seen_send[-1][0][1], converted)

            await client.send_file(PeerUser(1), b"x", caption=raw)
            self.assertEqual(seen_file[-1][1]["caption"], converted)

            # Non-HTML parse_mode and formatting_entities do NOT rewrite
            for kwargs in (
                {"parse_mode": None},
                {"parse_mode": "md"},
                {"parse_mode": lambda t: (t, [])},
                {"formatting_entities": [MessageEntityBold(0, 1)]},
            ):
                await message.edit(raw, **kwargs)
                self.assertEqual(seen_edit[-1][0][2], raw, kwargs)

                await message.respond(raw, **kwargs)
                self.assertEqual(seen_send[-1][0][1], raw, kwargs)

                await message.reply(raw, **kwargs)
                self.assertEqual(seen_send[-1][0][1], raw, kwargs)

                await client.send_message(PeerUser(1), raw, **kwargs)
                self.assertEqual(seen_send[-1][0][1], raw, kwargs)

                await client.send_file(PeerUser(1), b"x", caption=raw, **kwargs)
                self.assertEqual(seen_file[-1][1]["caption"], raw, kwargs)

            # answer() with non-HTML parse_mode does NOT rewrite
            await message_utils.answer(message, raw, parse_mode="md")
            self.assertEqual(seen_edit[-1][0][2], raw)

            await message_utils.answer(message, raw, parse_mode=None)
            self.assertEqual(seen_edit[-1][0][2], raw)

            # answer() with parse_mode=() sentinel falls back to client.parse_mode
            await message_utils.answer(message, raw, parse_mode=())
            self.assertEqual(seen_edit[-1][0][2], "✅")

    async def test_answer_with_formatting_entities_and_asfile(self):
        client = self._make_client(parse_mode="html", premium=False, enabled=True)
        message = self._make_message(client, out=True)
        message.delete = AsyncMock()
        raw_with_html = '<tg-emoji emoji-id="123">✅</tg-emoji> <b>literal</b>'
        caller_entities = [MessageEntityBold(0, 5)]

        seen_edit = []
        seen_file = []

        async def fake_edit(self_client, *args, **kwargs):
            seen_edit.append((args, kwargs))
            return "ok"

        async def fake_file(self_client, *args, **kwargs):
            seen_file.append((args, kwargs))
            return "ok"

        with (
            patch.object(herokutl.TelegramClient, "edit_message", fake_edit),
            patch.object(herokutl.TelegramClient, "send_file", fake_file),
        ):
            await message_utils.answer(
                message,
                raw_with_html,
                formatting_entities=caller_entities,
            )
            self.assertEqual(seen_edit[-1][0][2], raw_with_html)
            self.assertEqual(
                seen_edit[-1][1]["formatting_entities"], caller_entities
            )

            # asfile=True must not rewrite <tg-emoji> inside the file body
            # and must preserve caller parse_mode for send_file caption
            await message_utils.answer(
                message,
                raw_with_html,
                asfile=True,
                caption=raw_with_html,
                parse_mode=None,
            )
            file_obj = seen_file[-1][0][1]
            self.assertEqual(file_obj.getvalue().decode("utf-8"), raw_with_html)
            self.assertEqual(seen_file[-1][1]["caption"], raw_with_html)
            self.assertIsNone(seen_file[-1][1]["parse_mode"])

    async def test_telethon_bot_send_file_respects_parse_mode_and_entities(self):
        owner = FakeClient(premium=False, enabled=True)
        raw_bot_client = SimpleNamespace(
            parse_mode=None,
            send_file=AsyncMock(return_value="ok"),
        )
        bot = TelethonBot(raw_bot_client, owner)
        raw = '<tg-emoji emoji-id="123">✅</tg-emoji>'
        converted = '<a href="tg://emoji?id=123">✅</a>'

        await bot.send_file(1, b"x", caption=raw, parse_mode="html")
        self.assertEqual(raw_bot_client.send_file.call_args.kwargs["caption"], converted)

        for kwargs in (
            {},
            {"parse_mode": None},
            {"parse_mode": "md"},
            {"parse_mode": lambda t: (t, [])},
            {"formatting_entities": [MessageEntityBold(0, 1)]},
        ):
            await bot.send_file(1, b"x", caption=raw, **kwargs)
            self.assertEqual(
                raw_bot_client.send_file.call_args.kwargs["caption"], raw, kwargs
            )

        raw_bot_client.parse_mode = html_parser
        await bot.send_file(1, b"x", caption=raw)
        self.assertEqual(raw_bot_client.send_file.call_args.kwargs["caption"], converted)


if __name__ == "__main__":
    unittest.main()
