"""Unit tests for Layer 236 rich message rendering, TL serialization, and client helpers."""

import datetime
import json
import threading
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

import heroku.main  # noqa: F401
from herokutl._updates import EntityCache
from herokutl.extensions import BinaryReader, html as tl_html
from herokutl.tl import functions, types
from herokutl.tl.tlobject import DUMMY_MESSAGE_KWARGS, RESTRICT_IDS
from herokutl.tl.types import messages as msg_types

from heroku.inline.tl import TelethonBot
from heroku.tl_cache import CustomTelegramClient
from heroku.utils import other as other_mod
from heroku.utils import rich as rich_mod


def _sample_rich_message(text: str = "Hello") -> types.RichMessage:
    return types.RichMessage(
        blocks=[
            types.PageBlockParagraph(
                text=types.TextBold(text=types.TextPlain(text=text))
            )
        ],
        photos=[],
        documents=[],
        rtl=False,
        part=False,
    )


class RichMessageMonkeypatchTest(unittest.TestCase):
    def test_bytes_round_trip_matches_unpatched_tl_serialization(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        rich_obj = _sample_rich_message("Wire test")
        msg = types.Message(
            id=42,
            peer_id=types.PeerUser(user_id=123456),
            date=dt,
            message="fallback plain text",
            out=True,
            rich_message=rich_obj,
        )

        self.assertEqual(msg.rich_message, "<b>Wire test</b>")
        self.assertIs(msg.rich_message_entity, rich_obj)
        self.assertEqual(msg.message, "<b>Wire test</b>")
        self.assertEqual(msg.raw_text, "<b>Wire test</b>")

        raw = bytes(msg)
        self.assertIsInstance(raw, bytes)
        self.assertGreater(len(raw), 0)

        # Verify byte-for-byte identity with unpatched tl.types.Message._bytes
        raw_tl_cls = next(
            cls
            for cls in types.Message.__mro__
            if cls.__module__ == "herokutl.tl.types" and cls.__name__ == "Message"
        )
        unpatched = raw_tl_cls(
            id=42,
            peer_id=types.PeerUser(user_id=123456),
            date=dt,
            message="fallback plain text",
            out=True,
            rich_message=rich_obj,
        )
        self.assertEqual(raw, bytes(unpatched))

        decoded = BinaryReader(raw).tgread_object()
        self.assertIsInstance(decoded, types.Message)
        self.assertEqual(decoded.id, 42)
        self.assertEqual(decoded.peer_id, types.PeerUser(user_id=123456))
        self.assertEqual(decoded._heroku_message_text, "fallback plain text")
        self.assertEqual(decoded.rich_message_entity, rich_obj)
        self.assertEqual(decoded.rich_message, "<b>Wire test</b>")
        self.assertEqual(decoded.message, "<b>Wire test</b>")
        self.assertEqual(bytes(decoded), raw)

    def test_bytes_round_trip_with_empty_and_omitted_fallback_message(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        rich_obj = _sample_rich_message("No fallback")

        for fallback in ("", None):
            msg = types.Message(
                id=7,
                peer_id=types.PeerUser(user_id=999),
                date=dt,
                message=fallback,
                rich_message=rich_obj,
            )
            raw = bytes(msg)
            decoded = BinaryReader(raw).tgread_object()
            self.assertEqual(decoded._heroku_message_text, "")
            self.assertEqual(decoded.rich_message_entity, rich_obj)
            self.assertEqual(decoded.rich_message, "<b>No fallback</b>")

    def test_non_rich_message_empty_and_service_bytes_still_work(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        plain = types.Message(
            id=1,
            peer_id=types.PeerUser(user_id=100),
            date=dt,
            message="plain",
        )
        self.assertEqual(BinaryReader(bytes(plain)).tgread_object().message, "plain")

        empty = types.MessageEmpty(id=2, peer_id=None)
        self.assertIsInstance(BinaryReader(bytes(empty)).tgread_object(), types.MessageEmpty)

        service = types.MessageService(
            id=3,
            peer_id=types.PeerUser(user_id=100),
            date=dt,
            action=types.MessageActionEmpty(),
        )
        self.assertIsInstance(
            BinaryReader(bytes(service)).tgread_object(), types.MessageService
        )

    def test_restrict_ids_redaction_overrides_rich_message_everywhere(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        dummy_text = DUMMY_MESSAGE_KWARGS["message"]
        self.assertIn(777000, RESTRICT_IDS)

        for restricted_id in RESTRICT_IDS:
            # Incoming PM from restricted peer_id
            pm_msg = types.Message(
                id=10,
                peer_id=types.PeerUser(user_id=restricted_id),
                date=dt,
                message="Login code: 12345",
                rich_message=_sample_rich_message("Login code: 12345"),
            )
            self.assertEqual(pm_msg.message, dummy_text)
            self.assertEqual(pm_msg.raw_text, dummy_text)
            self.assertIsNone(pm_msg.rich_message)
            self.assertIsNone(pm_msg.rich_message_entity)
            self.assertIsNone(pm_msg.text)

            # With client attached, .text also returns the redacted text
            fake_client = SimpleNamespace(
                _self_id=555,
                _mb_entity_cache=EntityCache(),
                parse_mode=None,
            )
            pm_msg._finish_init(fake_client, {}, None)
            self.assertEqual(pm_msg.text, dummy_text)

            # Serialized wire bytes must NOT leak the redacted rich payload
            decoded = BinaryReader(bytes(pm_msg)).tgread_object()
            self.assertEqual(decoded.message, dummy_text)
            self.assertIsNone(decoded.rich_message)
            self.assertIsNone(decoded.rich_message_entity)

            # Message from restricted from_id in another chat
            chat_msg = types.Message(
                id=11,
                peer_id=types.PeerChat(chat_id=99999),
                from_id=types.PeerUser(user_id=restricted_id),
                date=dt,
                message="Secret",
                rich_message=_sample_rich_message("Secret"),
            )
            self.assertEqual(chat_msg.message, dummy_text)
            self.assertIsNone(chat_msg.rich_message)
            self.assertIsNone(chat_msg.rich_message_entity)

    def test_explicit_message_raw_text_and_text_mutations_override_rich_message(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        fake_client = SimpleNamespace(
            _self_id=555,
            _mb_entity_cache=EntityCache(),
            parse_mode=tl_html,
        )

        # 1. Mutating .message
        msg = types.Message(
            id=1,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="",
            rich_message=_sample_rich_message("Initial"),
        )
        msg._finish_init(fake_client, {}, None)
        self.assertEqual(msg.message, "<b>Initial</b>")
        self.assertEqual(msg.text, "<b>Initial</b>")
        msg.message = "overridden"
        self.assertEqual(msg.message, "overridden")
        self.assertEqual(msg.raw_text, "overridden")
        self.assertEqual(msg.text, "overridden")
        self.assertIsNone(msg.rich_message)
        self.assertIsNone(msg.rich_message_entity)

        # 2. Mutating .raw_text
        msg2 = types.Message(
            id=2,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="",
            rich_message=_sample_rich_message("Initial 2"),
        )
        msg2._finish_init(fake_client, {}, None)
        msg2.raw_text = "raw overridden"
        self.assertEqual(msg2.raw_text, "raw overridden")
        self.assertEqual(msg2.message, "raw overridden")
        self.assertEqual(msg2.text, "raw overridden")
        self.assertIsNone(msg2.rich_message)
        self.assertIsNone(msg2.rich_message_entity)

        # 3. Mutating .text with parse_mode client
        msg3 = types.Message(
            id=3,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="",
            rich_message=_sample_rich_message("Initial 3"),
        )
        msg3._finish_init(fake_client, {}, None)
        msg3.text = "<b>new text</b>"
        self.assertEqual(msg3.text, "<b>new text</b>")
        self.assertEqual(msg3.message, "new text")
        self.assertEqual(msg3.raw_text, "new text")
        self.assertIsNone(msg3.rich_message)
        self.assertIsNone(msg3.rich_message_entity)

        # 4. Mutating .text without client still preserves .text
        msg4 = types.Message(
            id=4,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="",
            rich_message=_sample_rich_message("Initial 4"),
        )
        msg4.text = "standalone text"
        self.assertEqual(msg4.text, "standalone text")
        self.assertEqual(msg4.message, "standalone text")
        self.assertEqual(msg4.raw_text, "standalone text")
        self.assertIsNone(msg4.rich_message)

        # 5. Assigning .rich_message later re-enables rich rendering
        replacement = _sample_rich_message("Restored")
        msg4.rich_message = replacement
        self.assertIs(msg4.rich_message_entity, replacement)
        self.assertEqual(msg4.rich_message, "<b>Restored</b>")
        self.assertEqual(msg4.message, "<b>Restored</b>")

        # 6. Accidental self-assignment of rendered HTML does not corrupt native entity
        msg4.rich_message = msg4.rich_message
        self.assertIs(msg4.rich_message_entity, replacement)
        self.assertEqual(msg4.rich_message, "<b>Restored</b>")
        self.assertIsInstance(bytes(msg4), bytes)

        # 7. Assigning an arbitrary str never stores a str as native TLObject
        msg4.rich_message = "<b>not a TLObject</b>"
        self.assertIsNone(msg4.rich_message_entity)
        self.assertIsNone(msg4.rich_message)
        self.assertIsInstance(bytes(msg4), bytes)

    def test_to_dict_to_json_stringify_equality_and_copy_tl(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        rich_a = _sample_rich_message("Same HTML")
        rich_rtl = types.RichMessage(
            blocks=rich_a.blocks,
            photos=[],
            documents=[],
            rtl=True,
            part=False,
        )
        rich_part = types.RichMessage(
            blocks=rich_a.blocks,
            photos=[],
            documents=[],
            rtl=False,
            part=True,
        )

        msg_a = types.Message(
            id=10,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback A",
            rich_message=rich_a,
        )
        msg_a_clone = types.Message(
            id=10,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback A",
            rich_message=rich_a,
        )
        msg_diff_fallback = types.Message(
            id=10,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback B",
            rich_message=rich_a,
        )
        msg_diff_rtl = types.Message(
            id=10,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback A",
            rich_message=rich_rtl,
        )
        msg_diff_part = types.Message(
            id=10,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback A",
            rich_message=rich_part,
        )

        d = msg_a.to_dict()
        self.assertEqual(d["message"], "fallback A")
        self.assertIsInstance(d["rich_message"], dict)
        self.assertEqual(d["rich_message"]["_"], "RichMessage")
        self.assertEqual(d["rich_message"], rich_a.to_dict())

        parsed_json = json.loads(msg_a.to_json())
        self.assertEqual(parsed_json["message"], "fallback A")
        self.assertEqual(parsed_json["rich_message"]["_"], "RichMessage")

        self.assertIn("RichMessage(", msg_a.stringify())

        # Equality distinguishes raw fallback text, rtl, and part despite identical HTML
        self.assertEqual(msg_a, msg_a_clone)
        self.assertNotEqual(msg_a, msg_diff_fallback)
        self.assertNotEqual(msg_a, msg_diff_rtl)
        self.assertNotEqual(msg_a, msg_diff_part)

        # RESTRICT_IDS message to_dict() stays redacted
        redacted = types.Message(
            id=11,
            peer_id=types.PeerUser(user_id=777000),
            date=dt,
            message="secret",
            rich_message=rich_a,
        )
        redacted_dict = redacted.to_dict()
        self.assertEqual(redacted_dict["message"], DUMMY_MESSAGE_KWARGS["message"])
        self.assertIsNone(redacted_dict["rich_message"])

        # _copy_tl preserves native RichMessage and raw fallback text cleanly
        copied = other_mod._copy_tl(msg_a)
        self.assertIsNot(copied, msg_a)
        self.assertIsInstance(copied, types.Message)
        self.assertEqual(copied.rich_message_entity, rich_a)
        self.assertEqual(copied._heroku_message_text, "fallback A")
        self.assertEqual(bytes(copied), bytes(msg_a))
        self.assertEqual(copied, msg_a)

        # _copy_tl still works on simple MessageEntity objects with overrides
        ent = types.MessageEntityBold(offset=2, length=5)
        ent_copy = other_mod._copy_tl(ent, offset=0, length=3)
        self.assertEqual(ent_copy, types.MessageEntityBold(offset=0, length=3))

    def test_raw_wire_guard_is_thread_local_reentrant_and_does_not_mutate_dict(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        rich_obj = _sample_rich_message("Concurrent")
        msg = types.Message(
            id=15,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="raw fallback",
            rich_message=rich_obj,
        )
        before_dict = dict(msg.__dict__)
        _ = bytes(msg)
        _ = msg.to_dict()
        self.assertEqual(msg.__dict__, before_dict)
        self.assertNotIn("_heroku_raw_wire", msg.__dict__)

        # Nested re-entrant context keeps raw wire active until outermost exits,
        # while another thread concurrently still sees rendered HTML.
        other_thread_values = []
        entered = threading.Event()
        release = threading.Event()

        def reader():
            entered.wait(timeout=5)
            other_thread_values.append((msg.message, msg.rich_message))
            release.set()

        t = threading.Thread(target=reader)
        t.start()
        try:
            with rich_mod._raw_wire_context(msg):
                self.assertEqual(msg.message, "raw fallback")
                self.assertIs(msg.rich_message, rich_obj)
                with rich_mod._raw_wire_context(msg):
                    self.assertEqual(msg.message, "raw fallback")
                    entered.set()
                    self.assertTrue(release.wait(timeout=5))
                # Still inside outer context
                self.assertEqual(msg.message, "raw fallback")
                self.assertIs(msg.rich_message, rich_obj)
        finally:
            entered.set()
            t.join(timeout=5)

        self.assertEqual(other_thread_values, [("<b>Concurrent</b>", "<b>Concurrent</b>")])
        self.assertEqual(msg.message, "<b>Concurrent</b>")
        self.assertEqual(msg.rich_message, "<b>Concurrent</b>")
        self.assertEqual(msg.__dict__, before_dict)


class RichClientHelpersTest(unittest.IsolatedAsyncioTestCase):
    def _make_custom_client(self, self_id: int = 555):
        client = object.__new__(CustomTelegramClient)
        client._mb_entity_cache = EntityCache(self_id=self_id)
        client.get_input_entity = AsyncMock(return_value=types.InputPeerSelf())
        client._get_peer = AsyncMock(return_value=types.PeerUser(user_id=self_id))
        client.build_reply_markup = Mock(return_value=None)
        client._get_response_message = Mock(return_value="from-updates")
        return client

    async def test_get_rich_message_raw_html_empty_and_message_empty(self):
        client = self._make_custom_client()
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        rich_obj = _sample_rich_message("Fetched")
        rich_msg = types.Message(
            id=50,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="fallback",
            rich_message=rich_obj,
        )
        plain_msg = types.Message(
            id=51,
            peer_id=types.PeerUser(user_id=123),
            date=dt,
            message="just plain",
        )
        unpatched_like = SimpleNamespace(rich_message=rich_obj)
        string_only = SimpleNamespace(rich_message="<b>not native</b>")

        responses = [
            msg_types.Messages(messages=[rich_msg], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[rich_msg], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[], topics=[], chats=[], users=[]),
            msg_types.MessagesNotModified(count=0),
            msg_types.Messages(
                messages=[types.MessageEmpty(id=50, peer_id=None)],
                topics=[],
                chats=[],
                users=[],
            ),
            msg_types.Messages(messages=[plain_msg], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[plain_msg], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[unpatched_like], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[unpatched_like], topics=[], chats=[], users=[]),
            msg_types.Messages(messages=[string_only], topics=[], chats=[], users=[]),
        ]
        response_iter = iter(responses)

        async def fake_call(_request):
            return next(response_iter)

        with patch.object(CustomTelegramClient, "__call__", side_effect=fake_call):
            self.assertIs(await client.get_rich_message("me", 50, raw=True), rich_obj)
            self.assertEqual(
                await client.get_rich_message("me", 50, raw=False),
                "<b>Fetched</b>",
            )
            self.assertIsNone(await client.get_rich_message("me", 50, raw=True))
            self.assertIsNone(await client.get_rich_message("me", 50, raw=False))
            self.assertIsNone(await client.get_rich_message("me", 50, raw=True))
            self.assertIsNone(await client.get_rich_message("me", 50, raw=True))
            self.assertIsNone(await client.get_rich_message("me", 51, raw=True))
            self.assertIsNone(await client.get_rich_message("me", 51, raw=False))
            self.assertIs(await client.get_rich_message("me", 52, raw=True), rich_obj)
            self.assertEqual(
                await client.get_rich_message("me", 52, raw=False),
                "<b>Fetched</b>",
            )
            self.assertIsNone(await client.get_rich_message("me", 53, raw=True))

    async def test_custom_client_send_rich_message_updates_and_short_sent(self):
        client = self._make_custom_client(self_id=777)
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        markup = types.ReplyInlineMarkup(
            rows=[
                types.KeyboardInlineButtonRow(
                    buttons=[
                        types.KeyboardInlineButton(
                            text="Docs",
                            type=types.InlineButtonTypeUrl(url="https://example.com"),
                        )
                    ]
                )
            ]
        )
        client.build_reply_markup = Mock(return_value=markup)
        entity_bold = types.MessageEntityBold(offset=0, length=2)
        short_sent = types.UpdateShortSentMessage(
            id=901,
            pts=1,
            pts_count=1,
            date=dt,
            out=True,
            media=types.MessageMediaEmpty(),
            entities=[entity_bold],
            ttl_period=60,
        )
        native_rich = _sample_rich_message("Native PM")

        # 1. Standard Updates response delegates to _get_response_message
        updates_resp = types.Updates(updates=[], users=[], chats=[], date=dt, seq=0)
        with patch.object(
            CustomTelegramClient, "__call__", AsyncMock(return_value=updates_resp)
        ):
            res = await client.send_rich_message("me", html="<b>Hi</b>")
            self.assertEqual(res, "from-updates")
            client._get_response_message.assert_called_once()

        # 2. UpdateShortSentMessage with html=...
        client._get_response_message.reset_mock()
        with patch.object(
            CustomTelegramClient, "__call__", AsyncMock(return_value=short_sent)
        ):
            msg = await client.send_rich_message(
                "me",
                html="<b>Hi</b>",
                reply_to=100,
                top_msg_id=10,
                silent=True,
                buttons=markup,
            )
            client._get_response_message.assert_not_called()
            self.assertIsInstance(msg, types.Message)
            self.assertEqual(msg.id, 901)
            self.assertEqual(msg.peer_id, types.PeerUser(user_id=777))
            self.assertEqual(msg.date, dt)
            self.assertTrue(msg.out)
            self.assertTrue(msg.silent)
            self.assertEqual(msg.message, "Hi")
            self.assertEqual(msg.entities, [entity_bold])
            self.assertEqual(msg.ttl_period, 60)
            self.assertIs(msg.reply_markup, markup)
            self.assertIsNone(msg.media)  # MessageMediaEmpty normalized to None
            self.assertIsInstance(msg.reply_to, types.MessageReplyHeader)
            self.assertEqual(msg.reply_to.reply_to_msg_id, 100)
            self.assertEqual(msg.reply_to.reply_to_top_id, 10)
            self.assertTrue(msg.reply_to.forum_topic)
            self.assertIs(msg._client, client)
            self.assertEqual(msg._input_chat, types.InputPeerSelf())
            self.assertIsNone(msg.rich_message_entity)

        # 3. UpdateShortSentMessage with native RichMessage preserves rich_message
        with patch.object(
            CustomTelegramClient, "__call__", AsyncMock(return_value=short_sent)
        ):
            msg = await client.send_rich_message("me", rich_message=native_rich)
            self.assertIsInstance(msg, types.Message)
            self.assertEqual(msg.id, 901)
            self.assertIs(msg.rich_message_entity, native_rich)
            self.assertEqual(msg.rich_message, "<b>Native PM</b>")
            self.assertEqual(msg.message, "<b>Native PM</b>")
            self.assertIs(msg._client, client)

    async def test_telethon_bot_send_rich_message_updates_and_short_sent(self):
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        raw_client = AsyncMock()
        raw_client._self_id = 888
        raw_client._mb_entity_cache = EntityCache()
        raw_client.get_input_entity = AsyncMock(
            return_value=types.InputPeerUser(user_id=321, access_hash=0)
        )
        raw_client._get_peer = AsyncMock(return_value=types.PeerUser(user_id=321))
        raw_client.build_reply_markup = Mock(return_value=None)
        updates_msg = types.Message(
            id=55,
            peer_id=types.PeerUser(user_id=321),
            date=dt,
            message="ok",
        )
        raw_client._get_response_message = Mock(return_value=updates_msg)
        bot = TelethonBot(raw_client)

        # 1. Updates response
        raw_client.return_value = types.Updates(
            updates=[], users=[], chats=[], date=dt, seq=0
        )
        res = await bot.send_rich_message(321, html="<b>Hello</b>")
        self.assertIs(res, updates_msg)
        self.assertEqual(res.message_id, 55)

        # 2. UpdateShortSentMessage response
        raw_client._get_response_message.reset_mock()
        short_sent = types.UpdateShortSentMessage(
            id=902,
            pts=2,
            pts_count=1,
            date=dt,
            out=True,
            ttl_period=30,
        )
        raw_client.return_value = short_sent
        native_rich = types.RichMessage(
            blocks=[
                types.PageBlockParagraph(
                    text=types.TextBold(text=types.TextPlain(text="Bot PM"))
                ),
                types.PageBlockMap(
                    geo=types.GeoPoint(long=1.0, lat=2.0, access_hash=0),
                    zoom=10,
                    w=100,
                    h=100,
                    caption=types.PageCaption(
                        text=types.TextEmpty(), credit=types.TextEmpty()
                    ),
                ),
            ],
            photos=[],
            documents=[],
            rtl=False,
            part=False,
        )
        msg = await bot.send_rich_message(
            321,
            rich_message=native_rich,
            message_thread_id=77,
            disable_notification=True,
        )
        sent_request = raw_client.call_args.args[0]
        self.assertIsInstance(sent_request, functions.messages.SendMessageRequest)
        self.assertIsInstance(sent_request.rich_message, types.InputRichMessage)
        self.assertIsInstance(sent_request.rich_message.blocks[1], types.InputPageBlockMap)

        raw_client._get_response_message.assert_not_called()
        self.assertIsInstance(msg, types.Message)
        self.assertEqual(msg.id, 902)
        self.assertEqual(msg.message_id, 902)
        self.assertEqual(msg.peer_id, types.PeerUser(user_id=321))
        self.assertEqual(msg.ttl_period, 30)
        self.assertTrue(msg.silent)
        self.assertIsInstance(msg.reply_to, types.MessageReplyHeader)
        self.assertEqual(msg.reply_to.reply_to_msg_id, 77)
        self.assertIs(msg.rich_message_entity, native_rich)
        self.assertEqual(msg.rich_message, "<b>Bot PM</b>")
        self.assertIs(msg._client, raw_client)

        # 3. TelethonBot.edit_rich_message and _rich_input also convert RichMessage -> InputRichMessage
        converted = bot._rich_input(rich_message=native_rich)
        self.assertIsInstance(converted, types.InputRichMessage)
        self.assertIsInstance(
            CustomTelegramClient._rich_output_to_input(native_rich),
            types.InputRichMessage,
        )
        await bot.edit_rich_message(
            rich_message=native_rich,
            chat_id=321,
            message_id=902,
        )
        edit_req = raw_client.call_args.args[0]
        self.assertIsInstance(edit_req, functions.messages.EditMessageRequest)
        self.assertIsInstance(edit_req.rich_message, types.InputRichMessage)

    async def test_build_short_sent_message_reply_to_variants(self):
        client = self._make_custom_client(self_id=777)
        peer_pairs = [
            (types.InputPeerSelf(), types.PeerUser(user_id=777)),
            (types.InputPeerUser(user_id=444, access_hash=1), types.PeerUser(user_id=444)),
            (types.InputPeerChannel(channel_id=888, access_hash=2), types.PeerChannel(channel_id=888)),
        ]

        async def fake_get_peer(inp):
            for k, v in peer_pairs:
                if k == inp:
                    return v
            return types.PeerUser(user_id=777)

        client._get_peer = AsyncMock(side_effect=fake_get_peer)
        dt = datetime.datetime(2026, 5, 1, 12, 0, 0, tzinfo=datetime.timezone.utc)
        short_sent = types.UpdateShortSentMessage(
            id=950, pts=3, pts_count=1, date=dt, out=True
        )

        # 1. InputReplyToMessage with quote_text, quote_rich, and reply_to_peer_id
        quote_rich = [types.TextBold(text=types.TextPlain(text="quoted"))]
        req_quote = functions.messages.SendMessageRequest(
            peer=types.InputPeerSelf(),
            message="hi",
            reply_to=types.InputReplyToMessage(
                reply_to_msg_id=12,
                top_msg_id=3,
                reply_to_peer_id=types.InputPeerChannel(channel_id=888, access_hash=2),
                quote_text="quoted",
                quote_entities=[types.MessageEntityBold(offset=0, length=6)],
                quote_offset=4,
                todo_item_id=2,
                poll_option=b"a",
                quote_rich=quote_rich,
            ),
        )
        msg_quote = await rich_mod.build_short_sent_message(
            client, req_quote, short_sent, types.InputPeerSelf()
        )
        self.assertIsInstance(msg_quote.reply_to, types.MessageReplyHeader)
        self.assertTrue(msg_quote.reply_to.quote)
        self.assertTrue(msg_quote.reply_to.forum_topic)
        self.assertEqual(msg_quote.reply_to.reply_to_msg_id, 12)
        self.assertEqual(msg_quote.reply_to.reply_to_top_id, 3)
        self.assertEqual(
            msg_quote.reply_to.reply_to_peer_id, types.PeerChannel(channel_id=888)
        )
        self.assertEqual(msg_quote.reply_to.quote_text, "quoted")
        self.assertEqual(msg_quote.reply_to.quote_rich, quote_rich)
        self.assertEqual(msg_quote.reply_to.quote_offset, 4)
        self.assertEqual(msg_quote.reply_to.todo_item_id, 2)
        self.assertEqual(msg_quote.reply_to.poll_option, b"a")
        self.assertIsInstance(bytes(msg_quote), bytes)

        # 2. InputReplyToStory -> MessageReplyStoryHeader
        req_story = functions.messages.SendMessageRequest(
            peer=types.InputPeerSelf(),
            message="story reply",
            reply_to=types.InputReplyToStory(
                peer=types.InputPeerUser(user_id=444, access_hash=1),
                story_id=55,
            ),
        )
        msg_story = await rich_mod.build_short_sent_message(
            client, req_story, short_sent, types.InputPeerSelf()
        )
        self.assertIsInstance(msg_story.reply_to, types.MessageReplyStoryHeader)
        self.assertEqual(msg_story.reply_to.peer, types.PeerUser(user_id=444))
        self.assertEqual(msg_story.reply_to.story_id, 55)
        self.assertIsInstance(bytes(msg_story), bytes)

        # 3. Unknown / unsupported InputReplyTo* falls back to None (never leaks Input*)
        for unsupported in (
            types.InputReplyToMonoForum(
                monoforum_peer_id=types.InputPeerUser(user_id=444, access_hash=1)
            ),
            types.InputReplyToEphemeralMessage(id=9),
        ):
            req_other = functions.messages.SendMessageRequest(
                peer=types.InputPeerSelf(),
                message="other",
                reply_to=unsupported,
            )
            msg_other = await rich_mod.build_short_sent_message(
                client, req_other, short_sent, types.InputPeerSelf()
            )
            self.assertIsNone(msg_other.reply_to)
            self.assertIsInstance(bytes(msg_other), bytes)


class RichLayer236RenderingTest(unittest.TestCase):
    def test_plain_text_helper_recursively_extracts_all_rich_text_variants(self):
        nested = types.TextConcat(
            texts=[
                types.TextPlain(text="a"),
                types.TextBold(text=types.TextItalic(text=types.TextPlain(text="b"))),
                types.TextUnderline(text=types.TextStrike(text=types.TextPlain(text="c"))),
                types.TextFixed(text=types.TextPlain(text="d")),
                types.TextSubscript(text=types.TextPlain(text="e")),
                types.TextSuperscript(text=types.TextPlain(text="f")),
                types.TextMarked(text=types.TextPlain(text="g")),
                types.TextSpoiler(text=types.TextPlain(text="h")),
                types.TextUrl(text=types.TextPlain(text="i"), url="https://x", webpage_id=0),
                types.TextEmail(text=types.TextPlain(text="j"), email="j@x.com"),
                types.TextPhone(text=types.TextPlain(text="k"), phone="+1"),
                types.TextAnchor(text=types.TextPlain(text="l"), name="a1"),
                types.TextCustomEmoji(document_id=123, alt="🔥"),
                types.TextAutoUrl(text=types.TextPlain(text="m")),
                types.TextAutoEmail(text=types.TextPlain(text="n")),
                types.TextAutoPhone(text=types.TextPlain(text="o")),
                types.TextMath(source="x+y"),
                types.TextDate(text=types.TextPlain(text="p"), date=None),
                types.TextTonAddress(text=types.TextPlain(text="q")),
                types.TextImage(document_id=1, w=10, h=10),
                types.TextEmpty(),
            ]
        )
        self.assertEqual(rich_mod._plain_text(nested), "abcdefghijkl🔥mnox+ypq")

    def test_auto_url_email_phone_render_clean_escaped_hrefs(self):
        # Simple TextPlain children — must never stringify TLObject
        auto_url = types.TextAutoUrl(text=types.TextPlain(text="https://example.com/a?x=1&y=2"))
        self.assertEqual(
            rich_mod._text(auto_url),
            '<a href="https://example.com/a?x=1&amp;y=2">https://example.com/a?x=1&amp;y=2</a>',
        )

        # Nested TextConcat with formatting and quote escaping in href
        nested_url = types.TextAutoUrl(
            text=types.TextConcat(
                texts=[
                    types.TextPlain(text='https://example.com/"'),
                    types.TextBold(text=types.TextPlain(text="q&1")),
                ]
            )
        )
        self.assertEqual(
            rich_mod._text(nested_url),
            '<a href="https://example.com/&quot;q&amp;1">https://example.com/"<b>q&amp;1</b></a>',
        )

        # TextAutoEmail adds mailto: once and supports nested formatting
        auto_email = types.TextAutoEmail(
            text=types.TextConcat(
                texts=[
                    types.TextBold(text=types.TextPlain(text="user+1")),
                    types.TextPlain(text="@example.com"),
                ]
            )
        )
        self.assertEqual(
            rich_mod._text(auto_email),
            '<a href="mailto:user+1@example.com"><b>user+1</b>@example.com</a>',
        )
        prefixed_email = types.TextAutoEmail(
            text=types.TextPlain(text="MAILTO:hello@example.com")
        )
        self.assertEqual(
            rich_mod._text(prefixed_email),
            '<a href="MAILTO:hello@example.com">MAILTO:hello@example.com</a>',
        )

        # TextAutoPhone adds tel: once and supports nested formatting
        auto_phone = types.TextAutoPhone(
            text=types.TextItalic(text=types.TextPlain(text="+1-555-0100"))
        )
        self.assertEqual(
            rich_mod._text(auto_phone),
            '<a href="tel:+1-555-0100"><i>+1-555-0100</i></a>',
        )
        prefixed_phone = types.TextAutoPhone(
            text=types.TextPlain(text="tel:+15550100")
        )
        self.assertEqual(
            rich_mod._text(prefixed_phone),
            '<a href="tel:+15550100">tel:+15550100</a>',
        )

        # Explicit TextEmail / TextPhone keep existing behavior and avoid double prefix
        self.assertEqual(
            rich_mod._text(types.TextEmail(text=types.TextPlain(text="Mail"), email="a@b.c")),
            '<a href="mailto:a@b.c">Mail</a>',
        )
        self.assertEqual(
            rich_mod._text(types.TextPhone(text=types.TextPlain(text="Call"), phone="+42")),
            '<a href="tel:+42">Call</a>',
        )

    def test_blockquote_pullquote_blockquote_blocks_and_page_caption(self):
        # PageBlockBlockquote with TextConcat + TextBold caption
        bq = types.PageBlockBlockquote(
            text=types.TextPlain(text="Quote body"),
            caption=types.TextConcat(
                texts=[
                    types.TextPlain(text="By "),
                    types.TextBold(text=types.TextPlain(text="Alice")),
                ]
            ),
        )
        self.assertEqual(
            rich_mod._block(bq),
            "<blockquote>Quote body<cite>By <b>Alice</b></cite></blockquote>",
        )

        # PageBlockPullquote with TextBold caption (must NOT strip <b>)
        pq = types.PageBlockPullquote(
            text=types.TextPlain(text="Pull body"),
            caption=types.TextBold(text=types.TextPlain(text="Bob")),
        )
        self.assertEqual(
            rich_mod._block(pq),
            "<blockquote>Pull body<cite><b>Bob</b></cite></blockquote>",
        )

        # PageBlockBlockquoteBlocks with TextConcat + TextItalic caption
        bqb = types.PageBlockBlockquoteBlocks(
            blocks=[types.PageBlockParagraph(text=types.TextPlain(text="Line 1"))],
            caption=types.TextConcat(
                texts=[
                    types.TextPlain(text="Source: "),
                    types.TextItalic(text=types.TextPlain(text="Carol")),
                ]
            ),
        )
        self.assertEqual(
            rich_mod._block(bqb),
            "<blockquote>Line 1<cite>Source: <i>Carol</i></cite></blockquote>",
        )

        # Empty caption omits <cite>
        bqb_empty = types.PageBlockBlockquoteBlocks(
            blocks=[types.PageBlockParagraph(text=types.TextPlain(text="Line 1"))],
            caption=types.TextEmpty(),
        )
        self.assertEqual(rich_mod._block(bqb_empty), "<blockquote>Line 1</blockquote>")

        # PageCaption(text, credit) on media & map blocks
        photo = types.PageBlockPhoto(
            photo_id=77,
            caption=types.PageCaption(
                text=types.TextBold(text=types.TextPlain(text="Sunset")),
                credit=types.TextItalic(text=types.TextPlain(text="Photographer")),
            ),
        )
        self.assertEqual(
            rich_mod._block(photo),
            "<i>[photo:77]</i><b>Sunset</b><cite><i>Photographer</i></cite>",
        )

        credit_only = types.PageBlockDocument(
            document_id=88,
            caption=types.PageCaption(
                text=types.TextEmpty(),
                credit=types.TextPlain(text="Archive"),
            ),
        )
        self.assertEqual(
            rich_mod._block(credit_only),
            "<i>[document:88]</i><cite>Archive</cite>",
        )

    def test_other_layer_236_fields_ordered_items_embed_details_date_and_map(self):
        # Ordered list item value + type (Layer 236 fields) and legacy num fallback
        ol = types.PageBlockOrderedList(
            items=[
                types.PageListOrderedItemText(
                    text=types.TextPlain(text="First"),
                    value=5,
                    type="a",
                ),
                types.PageListOrderedItemText(
                    text=types.TextPlain(text="Legacy"),
                    num="9",
                ),
            ],
            start=5,
            reversed=True,
            type="a",
        )
        self.assertEqual(
            rich_mod._block(ol),
            '<ol reversed start="5" type="a">'
            '<li value="5" type="a">First</li>'
            '<li value="9">Legacy</li>'
            "</ol>",
        )

        # PageBlockEmbed with url=None and html=None must NOT emit "None"
        embed = types.PageBlockEmbed(
            caption=types.PageCaption(
                text=types.TextPlain(text="Cap"),
                credit=types.TextEmpty(),
            ),
            url=None,
            html=None,
        )
        self.assertEqual(rich_mod._block(embed), "[embed]Cap")

        # InputPageBlockMap renders caption just like PageBlockMap
        input_map = types.InputPageBlockMap(
            geo=types.InputGeoPointEmpty(),
            zoom=10,
            w=100,
            h=100,
            caption=types.PageCaption(
                text=types.TextPlain(text="HQ"),
                credit=types.TextEmpty(),
            ),
        )
        self.assertEqual(rich_mod._block(input_map), "HQ")

        # PageBlockDetails open=True
        details = types.PageBlockDetails(
            title=types.TextPlain(text="More"),
            blocks=[types.PageBlockParagraph(text=types.TextPlain(text="Body"))],
            open=True,
        )
        self.assertEqual(
            rich_mod._block(details),
            "<details open><summary>More</summary>Body</details>",
        )

        # TextDate with date=None must NOT emit date="None"
        td = types.TextDate(text=types.TextPlain(text="soon"), date=None, relative=True)
        self.assertEqual(rich_mod._text(td), '<date date="" relative>soon</date>')

        # TextTonAddress renders inner text cleanly
        ton = types.TextTonAddress(text=types.TextPlain(text="EQ..."))
        self.assertEqual(rich_mod._text(ton), "EQ...")

    def test_button_supports_input_inline_button_type_user_profile(self):
        btn_input_user = types.PageButton(
            text=types.TextPlain(text="Alice"),
            type=types.InputInlineButtonTypeUserProfile(
                user_id=types.InputUser(user_id=12345, access_hash=99)
            ),
        )
        self.assertEqual(
            rich_mod._button(btn_input_user),
            '<tg-button type="url" url="tg://user?id=12345">Alice</tg-button>',
        )

        btn_from_msg = types.PageButton(
            text=types.TextPlain(text="Bob"),
            type=types.InputInlineButtonTypeUserProfile(
                user_id=types.InputUserFromMessage(
                    peer=types.InputPeerSelf(), msg_id=1, user_id=67890
                )
            ),
        )
        self.assertEqual(
            rich_mod._button(btn_from_msg),
            '<tg-button type="url" url="tg://user?id=67890">Bob</tg-button>',
        )

        btn_empty = types.PageButton(
            text=types.TextPlain(text="Nobody"),
            type=types.InputInlineButtonTypeUserProfile(user_id=types.InputUserEmpty()),
        )
        self.assertEqual(
            rich_mod._button(btn_empty),
            '<tg-button type="disabled">Nobody</tg-button>',
        )

        btn_output_user = types.PageButton(
            text=types.TextPlain(text="Carol"),
            type=types.InlineButtonTypeUserProfile(user_id=54321),
        )
        self.assertEqual(
            rich_mod._button(btn_output_user),
            '<tg-button type="url" url="tg://user?id=54321">Carol</tg-button>',
        )


if __name__ == "__main__":
    unittest.main()
