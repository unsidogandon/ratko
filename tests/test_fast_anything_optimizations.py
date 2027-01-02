"""Regression & differential tests for optimizations verified with fast-anything."""

import asyncio
import logging
import unittest
from types import SimpleNamespace

import emoji
import grapheme
import herokutl.extensions.html as tl_html
from herokutl.tl.types import (
    Message,
    MessageEntityBold,
    MessageEntityCode,
    MessageEntityItalic,
    MessageEntityTextUrl,
    PeerChannel,
)

# Preserve canonical import order (same as test_dispatcher_reactions.py)
import heroku.main as main_mod  # noqa: F401
from heroku import loader, translations, validators
from heroku.database import Database
from heroku.dispatcher import ALL_TAGS, CommandDispatcher
from heroku.inline.events import Events
from heroku.log import TelegramLogsHandler
from heroku.types import ConfigValue, Module
from heroku.utils import entity, grep, messages, other


def _reference_smart_split(text, entities, length=4096, split_on=("\n", " "), min_length=1):
    encoded = text.encode("utf-16le")
    pending_entities = entities
    text_offset = 0
    bytes_offset = 0
    text_length = len(text)
    bytes_length = len(encoded)

    while text_offset < text_length:
        if bytes_offset + length * 2 >= bytes_length:
            yield messages.parser.unparse(
                text[text_offset:],
                list(sorted(pending_entities, key=lambda x: (x.offset, -x.length))),
            )
            break

        codepoint_count = len(
            encoded[bytes_offset : bytes_offset + length * 2].decode(
                "utf-16le", errors="ignore"
            )
        )
        for search in split_on:
            search_index = text.rfind(
                search, text_offset + min_length, text_offset + codepoint_count
            )
            if search_index != -1:
                break
        else:
            search_index = text_offset + codepoint_count

        split_index = grapheme.safe_split_index(text, search_index)
        split_offset_utf16 = len(text[text_offset:split_index].encode("utf-16le")) // 2
        exclude = 0
        while (
            split_index + exclude < text_length
            and text[split_index + exclude] in split_on
        ):
            exclude += 1

        current_entities = []
        ents = pending_entities.copy()
        pending_entities = []
        for ent in ents:
            if ent.offset < split_offset_utf16 and ent.offset + ent.length > split_offset_utf16 + exclude:
                current_entities.append(other._copy_tl(ent, length=split_offset_utf16 - ent.offset))
                pending_entities.append(
                    other._copy_tl(
                        ent,
                        offset=0,
                        length=ent.offset + ent.length - split_offset_utf16 - exclude,
                    )
                )
            elif ent.offset < split_offset_utf16 < ent.offset + ent.length:
                current_entities.append(other._copy_tl(ent, length=split_offset_utf16 - ent.offset))
            elif ent.offset < split_offset_utf16:
                current_entities.append(ent)
            elif ent.offset + ent.length > split_offset_utf16 + exclude > ent.offset:
                pending_entities.append(
                    other._copy_tl(
                        ent,
                        offset=0,
                        length=ent.offset + ent.length - split_offset_utf16 - exclude,
                    )
                )
            elif ent.offset + ent.length > split_offset_utf16 + exclude:
                pending_entities.append(
                    other._copy_tl(ent, offset=ent.offset - split_offset_utf16 - exclude)
                )

        current_text = text[text_offset:split_index]
        yield messages.parser.unparse(
            current_text,
            list(sorted(current_entities, key=lambda x: (x.offset, -x.length))),
        )
        text_offset = split_index + exclude
        bytes_offset += len(current_text.encode("utf-16le"))


def _reference_filter_rich_lines(source, include, exclude):
    import html as html_mod

    parser = grep._RichGrepParser()
    parser.feed(source)
    parser.close()
    result = []
    for chunks in parser.lines:
        visible = "".join(text for text, _ in chunks)
        if not visible.strip():
            continue
        if include and include not in visible:
            continue
        if exclude and exclude in visible:
            continue
        matches = []
        start = 0
        while include and (start := visible.find(include, start)) >= 0:
            matches.append((start, start + len(include)))
            start += len(include)
        rendered = []
        offset = 0
        for text, emoji_id in chunks:
            pieces = []
            cursor = 0
            for start, end in matches:
                left, right = max(0, start - offset), min(len(text), end - offset)
                if left < right:
                    pieces.append(html_mod.escape(text[cursor:left], quote=False))
                    pieces.append("<u>" + html_mod.escape(text[left:right], quote=False) + "</u>")
                    cursor = right
            pieces.append(html_mod.escape(text[cursor:], quote=False))
            body = "".join(pieces)
            if emoji_id and emoji_id.isdecimal():
                body = f'<tg-emoji emoji-id="{emoji_id}">{body}</tg-emoji>'
            rendered.append(body)
            offset += len(text)
        result.append("".join(rendered))
    return result


class ExternalTranslatorAndValidatorsLazyTest(unittest.TestCase):
    def test_external_translator_loads_languages_on_demand(self):
        tr = translations.ExternalTranslator()
        self.assertEqual(dict.__len__(tr.data), 0)
        self.assertIn("en", tr.data)
        self.assertEqual(dict.__len__(tr.data), 0)

        val = tr.get("validators.boolean", "en")
        self.assertTrue(val)
        self.assertEqual(dict.__len__(tr.data), 1)
        with self.assertRaises(KeyError):
            _ = tr.data["nonexistent"]

        all_dict = tr.getdict("validators.boolean")
        self.assertEqual(set(all_dict.keys()), set(translations.SUPPORTED_LANGUAGES.keys()))

    def test_validators_lazy_doc_matches_eager_for_all_types(self):
        instances = [
            validators.Boolean(),
            validators.Integer(),
            validators.Integer(minimum=0, digits=4),
            validators.Integer(minimum=1, maximum=10),
            validators.Integer(maximum=-1),
            validators.Choice(["a", "b"]),
            validators.MultiChoice(["x", "y"]),
            validators.Series(validator=validators.Integer(minimum=1), min_len=1, max_len=5),
            validators.Series(fixed_len=2),
            validators.Link(),
            validators.String(),
            validators.String(length=3),
            validators.String(min_len=1, max_len=10),
            validators.RegExp(r"^\d+$"),
            validators.Float(minimum=0.0),
            validators.Float(minimum=1.5, maximum=5.5),
            validators.Union(validators.Boolean(), validators.Integer()),
            validators.NoneType(),
            validators.Emoji(min_len=1, max_len=3),
            validators.EntityLike(),
        ]
        for v in instances:
            self.assertIn("en", v.doc)
            self.assertIn("ru", v.doc)
            self.assertIsInstance(v.doc["en"], str)
            self.assertTrue(v.doc["en"])
            self.assertEqual(set(v.doc.keys()), set(translations.SUPPORTED_LANGUAGES.keys()))
            self.assertEqual(len(v.doc), len(translations.SUPPORTED_LANGUAGES))


class StringsOptimizationTest(unittest.TestCase):
    def test_strings_tracks_dynamic_lang_changes_and_empty_values(self):
        lang_box = {"lang": "ru en"}
        db = SimpleNamespace(get_nocopy=lambda o, k, d=None: lang_box["lang"], get=lambda o, k, d=None: lang_box["lang"])
        tr = SimpleNamespace(db=db, getkey=lambda k: False, raw_data={})

        class DemoMod:
            __module__ = "heroku.modules.demo"
            strings = {"a": "base_a", "empty": "base_empty"}
            strings_ru = {"a": "ru_a", "empty": ""}
            strings_de = {"a": "de_a"}

        s = translations.Strings(DemoMod(), tr)
        self.assertEqual(s["a"], "ru_a")
        # Falsy value in strings_ru falls back to base strings (original contract)
        self.assertEqual(s["empty"], "base_empty")
        lang_box["lang"] = "de"
        self.assertEqual(s["a"], "de_a")
        self.assertEqual(s["missing"], "Unknown strings: missing")
        self.assertEqual(list(translations.iter_language_codes("https://example.org/p.yml")), ["https://example.org/p.yml"])
        self.assertEqual(list(translations.iter_language_codes("ua")), ["uk", "ua"])


class LoggingRingBufferTest(unittest.TestCase):
    def test_deque_ring_buffer_capacity_and_clearlogs(self):
        seen = []

        class Sink(logging.Handler):
            def emit(self, record):
                seen.append(record.getMessage())

        sink = Sink()
        sink.setLevel(logging.INFO)
        handler = TelegramLogsHandler([sink], capacity=5)
        handler.tg_level = logging.CRITICAL + 1

        for i in range(12):
            rec = logging.LogRecord("heroku.test", logging.INFO, __file__, 1, f"m{i}", (), None)
            handler.emit(rec)

        self.assertEqual(len(handler.dump()), 5)
        self.assertEqual([r.getMessage() for r in handler.dump()], ["m7", "m8", "m9", "m10", "m11"])
        self.assertEqual(len(seen), 12)

        # Compatibility with .clearlogs direct list assignment
        handler.buffer = []
        handler.handledbuffer = []
        self.assertEqual(handler.dump(), [])
        rec = logging.LogRecord("heroku.test", logging.INFO, __file__, 1, "after", (), None)
        handler.emit(rec)
        self.assertEqual([r.getMessage() for r in handler.dump()], ["after"])


class DispatcherTagsOptimizationTest(unittest.IsolatedAsyncioTestCase):
    async def test_media_filters_read_telegram_media_wrappers(self):
        from herokutl.tl.types import MessageMediaDocument, MessageMediaPhoto

        dispatcher = object.__new__(CommandDispatcher)
        msg = Message(id=1, peer_id=PeerChannel(123), message="")
        for media, kind in (
            (MessageMediaPhoto(), "photos"),
            (MessageMediaDocument(document=SimpleNamespace(mime_type="video/mp4")), "videos"),
            (MessageMediaDocument(document=SimpleNamespace(mime_type="audio/mpeg")), "audios"),
        ):
            msg.media = media
            self.assertFalse(await dispatcher._handle_tags(msg, SimpleNamespace(**{f"only_{kind}": True})))
            self.assertTrue(await dispatcher._handle_tags(msg, SimpleNamespace(**{f"no_{kind}": True})))
        msg.media = MessageMediaDocument()
        self.assertEqual(messages.mime_type(msg), "")

    async def test_tag_ordering_and_dynamic_mutation(self):
        dispatcher = object.__new__(CommandDispatcher)

        def fn(msg):
            return None

        fn.only_messages = True
        fn.out = True
        fn.contains = "needle"

        msg = Message(id=1, peer_id=PeerChannel(123), date=None, message="haystack", out=False)
        ev = SimpleNamespace(message=msg)

        # "out" precedes "contains" in ALL_TAGS
        self.assertLess(ALL_TAGS.index("out"), ALL_TAGS.index("contains"))
        self.assertEqual(await dispatcher._handle_tags_ext(ev, fn), "out")
        self.assertTrue(await dispatcher._handle_tags(ev, fn))

        # Mutating tag value dynamically takes effect immediately
        fn.out = False
        self.assertEqual(await dispatcher._handle_tags_ext(ev, fn), "contains")

        msg2 = Message(id=2, peer_id=PeerChannel(123), date=None, message="has needle", out=False)
        ev2 = SimpleNamespace(message=msg2)
        self.assertIsNone(await dispatcher._handle_tags_ext(ev2, fn))
        self.assertFalse(await dispatcher._handle_tags(ev2, fn))

        # Adding a new tag dynamically takes effect immediately
        fn.only_reply = True
        self.assertEqual(await dispatcher._handle_tags_ext(ev2, fn), "only_reply")


class ModulesAndTypesOptimizationTest(unittest.TestCase):
    def test_handler_scan_skips_only_inherited_handler_maps(self):
        class M(Module):
            @property
            def broken(self):
                raise AssertionError("properties must never be evaluated")

        m = M()
        m.dynamic = lambda: None
        attrs = dict(loader.utils.iter_module_attrs(m))
        self.assertIs(attrs["dynamic"], m.dynamic)
        self.assertNotIn("broken", attrs)
        self.assertNotIn("commands", attrs)
        self.assertNotIn("heroku_commands", attrs)
        self.assertNotIn("watchers", attrs)
        self.assertIn("watchers", dict(loader.utils.iter_attrs(Module())))

    def test_get_members_matches_alphabetical_order_and_instance_callables(self):
        class M(Module):
            strings = {"name": "M"}

            async def zcmd(self, message):
                pass

            async def acmd(self, message):
                pass

            @property
            def broken_prop(self):
                raise AssertionError("properties must never be evaluated")

        m = M()
        m.dyn_handler = lambda msg: None
        m.dyn_handler.is_command = True
        cmds = m.heroku_commands
        self.assertEqual(list(cmds.keys()), ["a", "dyn_handler", "z"])

    def test_lookup_precedence_and_mutation_invalidation(self):
        mods = object.__new__(loader.Modules)
        mods.libraries = [SimpleNamespace(name="SharedLib")]
        m1 = type("AlphaMod", (), {"name": "SharedLib"})()
        m2 = type("BetaMod", (), {"name": "Beta"})()
        mods.modules = [m1, m2]

        # Library takes precedence over module with same name
        self.assertIs(mods.lookup("sharedlib"), mods.libraries[0])
        self.assertIs(mods.lookup("alphamod"), m1)
        self.assertIs(mods.lookup("beta"), m2)
        self.assertFalse(mods.lookup("missing"))

        # Direct rename invalidates on old name lookup and sees new name
        m2.name = "Gamma"
        self.assertFalse(mods.lookup("beta"))
        self.assertIs(mods.lookup("gamma"), m2)

        m3 = type("DeltaMod", (), {"name": "Delta"})()
        mods.modules.append(m3)
        self.assertIs(mods.lookup("delta"), m3)

    def test_config_value_non_string_and_string_literal(self):
        cv_int = ConfigValue("n", 5, validator=validators.Integer(minimum=1))
        cv_int.value = 10
        self.assertEqual(cv_int.value, 10)
        cv_int.value = "12"
        self.assertEqual(cv_int.value, 12)


class DatabaseCopyOptimizationTest(unittest.TestCase):
    def test_get_returns_isolated_copies_for_containers_and_exact_primitives(self):
        db = Database(SimpleNamespace(tg_id=1))
        db["Mod"] = {
            "num": 42,
            "txt": "hello",
            "flag": True,
            "nested": {"a": [1, {"b": [2, 3]}]},
        }
        self.assertEqual(db.get("Mod", "num"), 42)
        self.assertEqual(db.get("Mod", "txt"), "hello")
        self.assertIs(db.get("Mod", "flag"), True)

        snap = db.get("Mod", "nested")
        snap["a"][1]["b"].append(99)
        self.assertEqual(db["Mod"]["nested"]["a"][1]["b"], [2, 3])


class TextAndInlineDifferentialTest(unittest.TestCase):
    def test_remove_emoji_matches_reference(self):
        samples = [
            "",
            "plain ascii 12345 #*!?",
            "Привет 🚀 мир 🔥✨",
            "🎉❤️👍🐍🦀⚡",
            ["a", "🚀", "b"],
        ]
        for sample in samples:
            allchars = [s for s in sample]
            emoji_list = [c for c in allchars if c in emoji.EMOJI_DATA]
            expected = "".join([s for s in sample if not any(i in s for i in emoji_list)])
            self.assertEqual(entity.remove_emoji(sample), expected)

    def test_filter_rich_lines_matches_reference_across_html_edge_cases(self):
        cases = [
            (
                '<h1>Title</h1><p>Hello &amp; <b>world</b> <tg-emoji emoji-id="12345">✨</tg-emoji></p>'
                '<script>hidden module</script><style>.x{color:red}</style>'
                '<table><tr><th>A</th><th>B</th></tr><tr><td>Module 1</td><td>ok</td></tr></table>'
                '<img src="tg://emoji?id=999&x=1" alt="🔥"> Module 2\nplain < raw &lt; tag',
                "Module",
                "Module 2",
            ),
            ("plain text\nsecond line\nthird line", "", "second"),
            ("<!-- comment Module --><p>Visible Module</p>", "Module", ""),
            ('<p>a &lt; b</p><emoji id="777">cat</emoji> cat', "cat", ""),
        ]
        for source, inc, exc in cases:
            self.assertEqual(
                grep.filter_rich_lines(source, inc, exc),
                _reference_filter_rich_lines(source, inc, exc),
            )

    def test_smart_split_matches_reference_with_spanning_entities_and_emojis(self):
        html_doc = "\n".join(
            f'<b>Row {i}</b> <a href="https://example.org/{i}">link_{i}</a> '
            f"🚀✨ <code>code_{i}</code> привет мир"
            for i in range(60)
        )
        plain, ents = tl_html.parse(html_doc)
        # Add a huge entity spanning multiple chunks
        ents_with_span = list(ents) + [
            MessageEntityItalic(0, len(plain.encode("utf-16le")) // 2),
            MessageEntityBold(10, 400),
            MessageEntityCode(50, 0),
        ]
        snapshot = [(type(e), e.offset, e.length) for e in ents_with_span]

        expected = list(_reference_smart_split(plain, ents_with_span, length=256))
        actual = list(messages.smart_split(plain, ents_with_span, length=256))
        self.assertEqual(actual, expected)
        # Input entities must never be mutated
        self.assertEqual([(type(e), e.offset, e.length) for e in ents_with_span], snapshot)

    def test_inline_button_index_handles_shifted_rows_without_invalidation(self):
        mgr = object.__new__(Events)
        b1 = {"_callback_data": "k1", "callback": lambda *a: None}
        b2 = {"_callback_data": "k2", "callback": lambda *a: None}
        mgr._units = {"u1": {"type": "form", "buttons": [[b1], [b2]]}}
        mgr._callback_index = None
        mgr._callback_index_built_at = 0.0

        # Build index and verify fast-path hit
        self.assertEqual([u for u, _, _ in mgr._iter_callback_buttons("k2")], ["u1"])
        # Shift rows in place without invalidating index: fallback must still find b2
        mgr._units["u1"]["buttons"].reverse()
        self.assertEqual([u for u, _, _ in mgr._iter_callback_buttons("k2")], ["u1"])
        # Remove b2: must not yield stale button
        mgr._units["u1"]["buttons"] = [[b1]]
        self.assertEqual(list(mgr._iter_callback_buttons("k2")), [])


class UpstreamBetaFixesTest(unittest.TestCase):
    def test_validators_fixes(self):
        # NoneType accepts empty/None and rejects truthy values
        nt = validators.NoneType()
        self.assertIsNone(nt.validate(None))
        self.assertIsNone(nt.validate(""))
        with self.assertRaises(validators.ValidationError):
            nt.validate("not-empty")

        # EntityLike accepts numeric IDs, strips -100 prefix, does not crash on bare -100
        el = validators.EntityLike()
        self.assertEqual(el.validate("-100123456"), 123456)
        self.assertEqual(el.validate("-100"), -100)
        self.assertEqual(el.validate("12345"), 12345)
        self.assertEqual(el.validate("https://t.me/mychan"), "@mychan")
        self.assertEqual(el.validate("http://t.me/mychan"), "@mychan")

        # Choice & MultiChoice string fallback when literal_eval yields int
        self.assertEqual(validators.Choice(["1", "2"]).validate(1), "1")
        self.assertEqual(set(validators.MultiChoice(["1", "2"]).validate([1, "2"])), {"1", "2"})

    def test_args_rich_redact_and_premium_bot_username(self):
        from heroku._internal import redact, register_secret
        from heroku.utils import args as args_mod, rich as rich_mod

        self.assertEqual(args_mod.get_args(""), [])
        self.assertEqual(args_mod.get_args('.cmd "unclosed quote here'), ['"unclosed', "quote", "here"])

        plain_node = type("TextPlain", (), {"text": "line1\nline2"})()
        self.assertEqual(rich_mod._text(plain_node), "line1<br>line2")
        pre_node = type("PageBlockPreformatted", (), {"language": "py", "text": plain_node})()
        self.assertEqual(rich_mod._block(pre_node), '<pre><code class="language-py">line1\nline2</code></pre>')

        register_secret("known_secret_value_abc123")
        self.assertIn("[REDACTED]", redact("x=known_secret_value_abc123 token=guess123", heuristics=False))
        self.assertIn("token=guess123", redact("x=known_secret_value_abc123 token=guess123", heuristics=False))
        self.assertIn("token=[REDACTED]", redact("x=known_secret_value_abc123 token=guess123", heuristics=True))

        self.assertEqual(main_mod.normalize_inline_bot_username("@my_helper_ai"), "my_helper_ai")
        self.assertEqual(main_mod.normalize_inline_bot_username("cool_agent"), "cool_agent")
        self.assertIsNone(main_mod.normalize_inline_bot_username("invalid_xyz"))

    def test_tsec_time_parsing_and_formatting(self):
        from heroku.modules.heroku_security import HerokuSecurityMod

        sec = object.__new__(HerokuSecurityMod)
        sec._lookup = lambda _: []
        sec.strings = {
            "forever": "forever",
            "day": "day",
            "days": "days",
            "hour": "hour",
            "hours": "hours",
            "minute": "minute",
            "minutes": "minutes",
            "second": "second",
            "seconds": "seconds",
        }
        self.assertEqual(sec._extract_time(["1w", "2d12h"]), (9 * 86400 + 12 * 3600, None))
        self.assertEqual(sec._extract_time(["10x"]), (0, "10x"))
        self.assertEqual(sec._convert_time(86400 + 7200 + 120), "1 day 2 hours")
        self.assertEqual(sec._convert_time(0), "forever")

    def test_audit_regression_fixes(self):
        # 1. filter_rich_lines handles self-closing tags, Unicode line breaks, and unquoted src with '='
        self.assertEqual(
            grep.filter_rich_lines('<tg-emoji emoji-id="12345"/>hello', "", ""),
            ["hello"],
        )
        self.assertEqual(
            grep.filter_rich_lines("hello\u2028world", "hello", ""),
            ["<u>hello</u>\u2028world"],
        )
        self.assertEqual(
            grep.filter_rich_lines("<p><img src=tg://emoji?id=12345 alt=🔥> hello</p>", "hello", ""),
            ['<tg-emoji emoji-id="12345">🔥</tg-emoji> <u>hello</u>'],
        )
        self.assertEqual(
            grep.filter_rich_lines("<p><img src=tg://emoji?id=12345&foo=bar alt=ok> hi</p>", "", ""),
            ['<tg-emoji emoji-id="12345">ok</tg-emoji> hi'],
        )

        # 2. _LazyDocDict and _LazyExternalPacks support | operator before hydration
        from heroku.translations import ExternalTranslator
        self.assertGreater(len(validators.Boolean().doc | {}), 0)
        self.assertGreater(len({} | validators.Boolean().doc), 0)
        self.assertGreater(len(ExternalTranslator().data | {}), 0)

        # 3. smart_split makes forward progress on leading CRLF with min_length=0
        chunks = list(messages.smart_split("\r\n" + "hello " * 15, [], length=20, min_length=0))
        self.assertGreaterEqual(len(chunks), 2)

        # 4. Modules.lookup detects direct rename to an existing module's name, in-place replace, and non-str names
        mods = object.__new__(loader.Modules)
        mods.libraries = []
        m1 = type("ModOne", (), {"name": "One"})()
        m2 = type("ModTwo", (), {"name": "Two"})()
        mbad = type("ModBad", (), {"name": 12345})()
        mods.modules = [m1, m2, mbad]
        self.assertIs(mods.lookup("One"), m1)
        self.assertIs(mods.lookup("Two"), m2)
        # Rename earlier module to match already-loaded later module's name -> earlier wins
        m1.name = "Two"
        self.assertIs(mods.lookup("Two"), m1)
        m1.name = "RenamedOne"
        self.assertIs(mods.lookup("RenamedOne"), m1)
        self.assertIs(mods.lookup("Two"), m2)
        m3 = type("ModThree", (), {"name": "Three"})()
        mods.modules[0] = m3
        self.assertIs(mods.lookup("Three"), m3)

        # 5. TranslateMod normalizes uppercase codes and Google aliases
        from heroku.modules.translate import GOOGLE_LANG_ALIASES, LANG_CODES
        self.assertIn("en", LANG_CODES)
        self.assertEqual(GOOGLE_LANG_ALIASES["zh"], "zh-CN")
        self.assertEqual(GOOGLE_LANG_ALIASES["he"], "iw")
        self.assertEqual(GOOGLE_LANG_ALIASES["jv"], "jw")


if __name__ == "__main__":
    unittest.main()
