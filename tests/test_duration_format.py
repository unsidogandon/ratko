"""Tests for unified millisecond-preferring duration formatting across updater, eval, and terminal."""

import asyncio
from pathlib import Path
import re
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch

from herokutl.extensions import html as tl_html

import heroku.main  # noqa: F401
from heroku import utils
from heroku.modules import eval as eval_module
from heroku.modules import terminal as terminal_module
from heroku.modules import updater as updater_module
from heroku.translations import BaseTranslator, Strings, Translator


class _FakeDB:
    def __init__(self, values=None):
        self.values = dict(values or {})

    def get(self, owner, key, default=None):
        return self.values.get((owner, key), default)

    def set(self, owner, key, value):
        self.values[(owner, key)] = value


def _make_updater_stub(*, msg_ref="10:20", restart_ts=1000.0, modules_count=0):
    db = _FakeDB({("Updater", "modules_count"): modules_count})
    mod = object.__new__(updater_module.UpdaterMod)
    mod._restart_msg_lock = asyncio.Lock()
    mod._full_restart_done = False
    mod.db = db
    mod._db = db
    mod.allmodules = SimpleNamespace(modules=[])
    mod.strings = {
        "name": "Updater",
        "success": "SUCCESS:{0}",
        "full_success": "FULL_SUCCESS:{0}",
        "full_fail": "FULL_FAIL:{0}:{1}",
        "secure_boot_complete": "SECURE_OK:{0}",
        "secure_boot_fail": "SECURE_FAIL:{0}:{1}",
    }
    mod._store = {
        "selfupdatemsg": msg_ref,
        "restart_ts": restart_ts,
    }
    mod.get = lambda key, default=None: mod._store.get(key, default)
    mod.set = lambda key, value: mod._store.__setitem__(key, value)
    mod._exteragram_text = lambda text: text
    mod._client = SimpleNamespace(
        edit_message=AsyncMock(),
        delete_messages=AsyncMock(),
    )
    mod.inline = SimpleNamespace(
        bot=SimpleNamespace(edit_message_text=AsyncMock()),
        sanitise_text=lambda text: text,
    )
    return mod


class FormatDurationHelperTest(unittest.TestCase):
    def test_reexported_on_heroku_utils(self):
        self.assertTrue(callable(utils.format_duration))
        self.assertTrue(callable(utils.get_duration_units))

    def test_all_duration_ranges_default_units(self):
        cases = [
            (-5.0, "0ms"),
            (-0.0001, "0ms"),
            (0.0, "0ms"),
            (float("nan"), "0ms"),
            (float("inf"), "0ms"),
            (float("-inf"), "0ms"),
            (1e-6, "<0.01ms"),
            (4e-6, "<0.01ms"),
            (6e-6, "0.01ms"),
            (0.00004, "0.04ms"),
            (0.000049, "0.05ms"),
            (0.00005, "0.05ms"),
            (0.00006, "0.06ms"),
            (0.000075, "0.07ms"),
            (0.000076, "0.08ms"),
            (0.000094, "0.09ms"),
            (0.000095, "0.1ms"),
            (0.0004, "0.4ms"),
            (0.00094, "0.9ms"),
            (0.00096, "1ms"),
            (0.0124, "12ms"),
            (0.623, "623ms"),
            (0.9994, "999ms"),
            (0.9995, "1.00s"),
            (0.9996, "1.00s"),
            (1.0, "1.00s"),
            (1.543, "1.54s"),
            (75.2, "75.20s"),
            (1e308, f"{1e308:.2f}s"),
        ]
        for seconds, expected in cases:
            with self.subTest(seconds=seconds):
                rendered = utils.format_duration(seconds)
                self.assertEqual(rendered, expected)
                self.assertNotIn(",", rendered)
                self.assertNotEqual(rendered, "1000ms")

    def test_localized_units(self):
        self.assertEqual(
            utils.format_duration(0.0, ms_unit=" мс", s_unit=" сек"),
            "0 мс",
        )
        self.assertEqual(
            utils.format_duration(1e-6, ms_unit=" мс", s_unit=" сек"),
            "<0.01 мс",
        )
        self.assertEqual(
            utils.format_duration(0.00004, ms_unit=" мс", s_unit=" сек"),
            "0.04 мс",
        )
        self.assertEqual(
            utils.format_duration(0.0004, ms_unit=" мс", s_unit=" сек"),
            "0.4 мс",
        )
        self.assertEqual(
            utils.format_duration(0.623, ms_unit=" мс", s_unit=" сек"),
            "623 мс",
        )
        self.assertEqual(
            utils.format_duration(0.9997, ms_unit=" мс", s_unit=" сек"),
            "1.00 сек",
        )
        self.assertEqual(
            utils.format_duration(1.543, ms_unit=" мс", s_unit=" сек"),
            "1.54 сек",
        )

    def test_get_duration_units_handles_dict_and_real_strings_without_polluting_raw_data(self):
        self.assertEqual(utils.get_duration_units(None), ("ms", "s"))
        self.assertEqual(utils.get_duration_units({}), ("ms", "s"))
        self.assertEqual(
            utils.get_duration_units({"duration_ms": " мс", "duration_s": " сек"}),
            (" мс", " сек"),
        )
        # Whitespace-only units must fall back to defaults.
        self.assertEqual(
            utils.get_duration_units({"duration_ms": "   ", "duration_s": "\t"}),
            ("ms", "s"),
        )

        # Real Strings with Russian translator must return Russian units and never
        # touch Translator.raw_data["ms"] / raw_data["s"].
        db = SimpleNamespace(get=lambda *args, **kwargs: "ru")
        tr = Translator(client=None, db=db)
        asyncio.run(tr.init())
        dummy_mod = SimpleNamespace(__module__="heroku.modules.updater", strings={"name": "Updater"})
        real_strings = Strings(dummy_mod, tr)

        self.assertEqual(utils.get_duration_units(real_strings), (" мс", " сек"))
        self.assertNotIn("ms", tr.raw_data)
        self.assertNotIn("s", tr.raw_data)

        # Real Strings with missing translator must fall back to ("ms", "s"), not "Unknown strings: ..."
        fallback_strings = Strings(dummy_mod, None)
        self.assertEqual(utils.get_duration_units(fallback_strings), ("ms", "s"))


class UpdaterDurationFormatTest(unittest.IsolatedAsyncioTestCase):
    async def test_update_complete_and_full_restart_format_ms_seconds_and_na(self):
        updater = _make_updater_stub(msg_ref="10:20", restart_ts=1000.0, modules_count=0)

        with patch.object(updater_module.time, "time", return_value=1000.623):
            await updater.update_complete()
        updater._client.edit_message.assert_awaited_once_with(10, 20, "SUCCESS:623ms")

        updater._client.edit_message.reset_mock()
        with (
            patch.object(updater_module.time, "time", return_value=1001.543),
            patch.object(updater_module.asyncio, "sleep", AsyncMock()),
        ):
            await updater.full_restart_complete()
        updater._client.edit_message.assert_awaited_once_with(10, 20, "FULL_SUCCESS:1.54s")

    async def test_update_complete_localized_units_and_na_fallbacks(self):
        updater = _make_updater_stub(msg_ref="10:20", restart_ts=1000.0, modules_count=0)
        updater.strings.update({"duration_ms": " мс", "duration_s": " сек"})

        with patch.object(updater_module.time, "time", return_value=1000.42):
            await updater.update_complete()
        updater._client.edit_message.assert_awaited_once_with(10, 20, "SUCCESS:420 мс")

        for bad_ts in (None, "corrupt", True, float("nan"), float("inf")):
            with self.subTest(bad_ts=bad_ts):
                updater._client.edit_message.reset_mock()
                updater._full_restart_done = False
                updater.set("selfupdatemsg", "10:20")
                updater.set("restart_ts", bad_ts)
                with patch.object(updater_module.asyncio, "sleep", AsyncMock()):
                    await updater.full_restart_complete()
                updater._client.edit_message.assert_awaited_once_with(10, 20, "FULL_SUCCESS:n/a")


class EvalDurationFormatTest(unittest.IsolatedAsyncioTestCase):
    @staticmethod
    def _make_evaluator(strings=None):
        mod = object.__new__(eval_module.Evaluator)
        mod.db = _FakeDB()
        mod._db = mod.db
        mod.config = {"censor_guesses": False}
        mod.censor = lambda text: text
        mod.strings = strings if strings is not None else {
            "name": "Evaluator",
            "eval_py": "CODE:{2}",
            "eval_result": "|RES:{1}",
            "print_outp": "|OUT:{1}",
            "time_exec": "|TIME:{0}",
            "err": "ERR:{4}",
        }
        return mod

    async def test_timer_starts_after_getattrs_and_formats_duration(self):
        mod = self._make_evaluator()
        perf_values = iter([100.0000, 100.0004])

        async def slow_getattrs(message):
            # Sleep far longer than the measured 0.4ms execution window.
            await asyncio.sleep(0.06)
            return {}

        mod.getattrs = slow_getattrs
        message = SimpleNamespace(
            raw_text=".e 1 + 1",
            text=".e 1 + 1",
            file=None,
            get_reply_message=AsyncMock(return_value=None),
        )
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)

        with (
            patch.object(eval_module.utils, "get_args_raw", return_value="1 + 1"),
            patch.object(eval_module.utils, "answer", side_effect=fake_answer),
            patch.object(eval_module.time, "perf_counter", side_effect=lambda: next(perf_values)),
        ):
            await mod.e(message)

        self.assertEqual(len(answers), 1)
        self.assertIn("|RES:2", answers[0])
        self.assertTrue(answers[0].endswith("|TIME:0.4ms"), answers[0])

    async def test_real_wall_clock_slow_getattrs_does_not_inflate_exec_time(self):
        mod = self._make_evaluator()

        async def slow_getattrs(message):
            await asyncio.sleep(0.08)
            return {}

        mod.getattrs = slow_getattrs
        message = SimpleNamespace(
            raw_text=".e 40 + 2",
            text=".e 40 + 2",
            file=None,
            get_reply_message=AsyncMock(return_value=None),
        )
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)

        with (
            patch.object(eval_module.utils, "get_args_raw", return_value="40 + 2"),
            patch.object(eval_module.utils, "answer", side_effect=fake_answer),
        ):
            await mod.e(message)

        self.assertEqual(len(answers), 1)
        match = re.search(r"\|TIME:(.+)$", answers[0])
        self.assertIsNotNone(match)
        rendered_time = match.group(1)
        self.assertTrue(rendered_time.endswith("ms"), f"Expected fast ms timing, got {rendered_time!r}")
        if not rendered_time.startswith("&lt;"):
            self.assertLess(float(rendered_time.removesuffix("ms")), 50.0)

    async def test_getattrs_error_still_caught_and_formatted(self):
        mod = self._make_evaluator()
        mod.getattrs = AsyncMock(side_effect=RuntimeError("getattrs boom"))
        message = SimpleNamespace(
            raw_text=".e 1",
            text=".e 1",
            file=None,
            get_reply_message=AsyncMock(return_value=None),
        )
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)

        with (
            patch.object(eval_module.utils, "get_args_raw", return_value="1"),
            patch.object(eval_module.utils, "answer", side_effect=fake_answer),
        ):
            await mod.e(message)

        self.assertEqual(len(answers), 1)
        self.assertIn("getattrs boom", answers[0])

    async def test_eval_formats_seconds_with_localized_units(self):
        mod = self._make_evaluator(
            strings={
                "name": "Evaluator",
                "eval_py": "CODE:{2}",
                "eval_result": "|RES:{1}",
                "print_outp": "|OUT:{1}",
                "time_exec": "|TIME:{0}",
                "err": "ERR:{4}",
                "duration_ms": " мс",
                "duration_s": " сек",
            }
        )
        mod.getattrs = AsyncMock(return_value={})
        perf_values = iter([50.0, 51.543])
        message = SimpleNamespace(
            raw_text=".e 123",
            text=".e 123",
            file=None,
            get_reply_message=AsyncMock(return_value=None),
        )
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)

        with (
            patch.object(eval_module.utils, "get_args_raw", return_value="123"),
            patch.object(eval_module.utils, "answer", side_effect=fake_answer),
            patch.object(eval_module.time, "perf_counter", side_effect=lambda: next(perf_values)),
        ):
            await mod.e(message)

        self.assertEqual(len(answers), 1)
        self.assertTrue(answers[0].endswith("|TIME:1.54 сек"), answers[0])

    async def test_eval_escapes_sub_hundredth_ms_for_html_safety(self):
        mod = self._make_evaluator(
            strings={
                "name": "Evaluator",
                "eval_py": "<b>{2}</b>",
                "eval_result": "|<b>{1}</b>",
                "print_outp": "",
                "time_exec": " <b>Time: {}</b>",
                "err": "ERR:{4}",
                "duration_ms": " мс",
                "duration_s": " сек",
            }
        )
        mod.getattrs = AsyncMock(return_value={})
        perf_values = iter([50.0, 50.000001])
        message = SimpleNamespace(
            raw_text=".e 1",
            text=".e 1",
            file=None,
            get_reply_message=AsyncMock(return_value=None),
        )
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)

        with (
            patch.object(eval_module.utils, "get_args_raw", return_value="1"),
            patch.object(eval_module.utils, "answer", side_effect=fake_answer),
            patch.object(eval_module.time, "perf_counter", side_effect=lambda: next(perf_values)),
        ):
            await mod.e(message)

        self.assertEqual(len(answers), 1)
        self.assertIn("<b>Time: &lt;0.01 мс</b>", answers[0])
        self.assertIsNotNone(tl_html._fast_parse_html(answers[0]))
        plain, _ = tl_html.parse(answers[0])
        self.assertIn("Time: <0.01 мс", plain)


class TerminalDurationFormatTest(unittest.IsolatedAsyncioTestCase):
    async def test_message_editor_uses_perf_counter_and_format_duration(self):
        strings = {
            "running": "CMD:{}",
            "finished": "|RC:{}",
            "stdout": "|OUT:",
            "stderr": "|ERR:",
            "end": "|END",
            "time_exec": "|TIME:{}",
        }
        perf_values = iter([10.0, 10.1234])
        answers = []

        async def fake_answer(msg, text):
            answers.append(text)
            return msg

        with (
            patch.object(terminal_module.time, "perf_counter", side_effect=lambda: next(perf_values)),
            patch.object(terminal_module.utils, "answer", side_effect=fake_answer),
        ):
            editor = terminal_module.MessageEditor(
                message=SimpleNamespace(),
                command="echo hi",
                config={},
                strings=strings,
                request_message=SimpleNamespace(),
            )
            await editor.cmd_ended(0)

        self.assertEqual(len(answers), 1)
        self.assertTrue(answers[0].endswith("|TIME:123ms"), answers[0])

    async def test_inline_message_editor_uses_perf_counter_reset_and_localized_units(self):
        strings = {
            "running": "CMD:{}",
            "finished": "|RC:{}",
            "stdout": "|OUT:",
            "stderr": "|ERR:",
            "end": "|END",
            "time_exec": "|TIME:{}",
            "duration_ms": " мс",
            "duration_s": " сек",
        }
        perf_values = iter([20.0, 20.623, 30.0, 33.456])
        form = SimpleNamespace(edit=AsyncMock())

        with patch.object(terminal_module.time, "perf_counter", side_effect=lambda: next(perf_values)):
            editor = terminal_module.InlineMessageEditor(
                form=form,
                command="ls",
                strings=strings,
                config={},
            )
            await editor.cmd_ended(0)
            first_text = form.edit.await_args_list[-1].args[0]
            self.assertTrue(first_text.endswith("|TIME:623 мс"), first_text)

            editor.reset("sleep 3")
            await editor.cmd_ended(0)
            second_text = form.edit.await_args_list[-1].args[0]
            self.assertTrue(second_text.endswith("|TIME:3.46 сек"), second_text)


class AllLangpacksDurationFormatTest(unittest.TestCase):
    def test_all_11_langpacks_format_durations_cleanly_with_valid_html_and_no_double_units(self):
        langpacks_dir = Path(updater_module.__file__).resolve().parent.parent / "langpacks"
        pack_paths = sorted(langpacks_dir.glob("*.yml"))
        self.assertEqual(len(pack_paths), 11)

        double_unit_re = re.compile(
            r"\d(?:\.\d+)?\s*(?:ms|мс|s|сек|сiк|秒)\s*(?:秒|(?:s|ms|sec|сек|с|сiк|Sekunden)\b)"
            r"|n/a\s*(?:秒|(?:s|ms|sec|сек|с|сiк|Sekunden)\b)"
            r"|\d+,\d+"
        )

        for path in pack_paths:
            parsed = BaseTranslator._parse_pack(
                path.read_text(encoding="utf-8"),
                path.suffix,
            )
            is_unsido = path.name == "unsido.yml"

            for section in ("updater", "eval", "terminal"):
                sec_data = parsed[section]
                if not is_unsido:
                    self.assertIn(
                        "duration_ms",
                        sec_data,
                        f"Missing {section}.duration_ms in {path.name}",
                    )
                    self.assertIn(
                        "duration_s",
                        sec_data,
                        f"Missing {section}.duration_s in {path.name}",
                    )

            for sample_secs in (1e-6, 0.0004, 0.623, 1.543):
                for section, key, extra in (
                    ("updater", "success", ()),
                    ("updater", "full_success", ()),
                    ("updater", "full_fail", (3,)),
                    ("updater", "secure_boot_complete", ()),
                    ("updater", "secure_boot_fail", (2,)),
                    ("eval", "time_exec", ()),
                    ("terminal", "time_exec", ()),
                ):
                    ms_unit, s_unit = utils.get_duration_units(parsed[section])
                    formatted_dur = utils.format_duration(
                        sample_secs,
                        ms_unit=ms_unit,
                        s_unit=s_unit,
                    )
                    escaped_dur = utils.escape_html(formatted_dur)
                    rendered = parsed[section][key].format(escaped_dur, *extra)
                    if not is_unsido:
                        self.assertIn(escaped_dur, rendered)
                    self.assertIsNone(
                        double_unit_re.search(rendered),
                        f"Double unit or decimal comma in {path.name} {section}.{key}: {rendered!r}",
                    )
                    self.assertIsNotNone(
                        tl_html._fast_parse_html(rendered),
                        f"HTML fell off fast path in {path.name} {section}.{key}: {rendered!r}",
                    )
                    plain, _ = tl_html.parse(rendered)
                    self.assertTrue(plain.strip(), f"Empty parsed HTML in {path.name} {section}.{key}")
                    if not is_unsido:
                        self.assertIn(formatted_dur, plain)

            # Verify "n/a" renders cleanly for updater keys without trailing unit artifacts.
            for key, extra in (
                ("success", ()),
                ("full_success", ()),
                ("full_fail", (3,)),
                ("secure_boot_complete", ()),
                ("secure_boot_fail", (2,)),
            ):
                rendered_na = parsed["updater"][key].format("n/a", *extra)
                self.assertIsNone(
                    double_unit_re.search(rendered_na),
                    f"Trailing unit after n/a in {path.name} updater.{key}: {rendered_na!r}",
                )
                plain, _ = tl_html.parse(rendered_na)
                self.assertTrue(plain.strip())


if __name__ == "__main__":
    unittest.main()
