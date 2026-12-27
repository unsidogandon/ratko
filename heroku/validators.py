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

import functools
import re
import typing
from collections.abc import Callable

from . import utils
from .translations import SUPPORTED_LANGUAGES, fmt, translator

ConfigAllowedTypes = typing.Union[tuple, list, str, int, bool, None]

_ALLOWED_EMOJIS: set[str] | None = None


def _get_allowed_emojis() -> set[str]:
    global _ALLOWED_EMOJIS
    if _ALLOWED_EMOJIS is None:
        import emoji

        _ALLOWED_EMOJIS = set(emoji.EMOJI_DATA.keys())
    return _ALLOWED_EMOJIS


def __getattr__(name: str):
    if name == "ALLOWED_EMOJIS":
        return _get_allowed_emojis()
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


class _LazyDocDict(dict):
    """Language-keyed validator doc dict computed lazily per requested language."""

    __slots__ = ("_builder", "_loaded_all")

    def __init__(self, builder: Callable[[str], str]):
        super().__init__()
        self._builder = builder
        self._loaded_all = False

    def _ensure_all(self) -> None:
        if not self._loaded_all:
            self._loaded_all = True
            for lang in SUPPORTED_LANGUAGES:
                if not dict.__contains__(self, lang):
                    dict.__setitem__(self, lang, self._builder(lang))

    def __missing__(self, lang: str) -> str:
        if lang not in SUPPORTED_LANGUAGES:
            raise KeyError(lang)
        value = self._builder(lang)
        dict.__setitem__(self, lang, value)
        return value

    def __contains__(self, lang: object) -> bool:
        return dict.__contains__(self, lang) or lang in SUPPORTED_LANGUAGES

    def get(self, lang: str, default=None):
        if dict.__contains__(self, lang):
            return dict.__getitem__(self, lang)
        if lang in SUPPORTED_LANGUAGES:
            return self[lang]
        return default

    def __iter__(self):
        self._ensure_all()
        return dict.__iter__(self)

    def __len__(self) -> int:
        self._ensure_all()
        return dict.__len__(self)

    def keys(self):
        self._ensure_all()
        return dict.keys(self)

    def values(self):
        self._ensure_all()
        return dict.values(self)

    def items(self):
        self._ensure_all()
        return dict.items(self)

    def copy(self):
        self._ensure_all()
        return dict.copy(self)

    def __eq__(self, other):
        self._ensure_all()
        if isinstance(other, _LazyDocDict):
            other._ensure_all()
        return dict.__eq__(self, other)

    def __repr__(self):
        self._ensure_all()
        return dict.__repr__(self)

    def __or__(self, other):
        self._ensure_all()
        if isinstance(other, _LazyDocDict):
            other._ensure_all()
        return dict.__or__(self, other)

    def __ror__(self, other):
        self._ensure_all()
        if isinstance(other, _LazyDocDict):
            other._ensure_all()
        return dict.__ror__(self, other)

    def __ior__(self, other):
        self._ensure_all()
        if isinstance(other, _LazyDocDict):
            other._ensure_all()
        return dict.__ior__(self, other)


def _lazy_doc(key: str, **kwargs) -> _LazyDocDict:
    if kwargs:
        return _LazyDocDict(lambda lang: fmt(translator.get(key, lang), kwargs))
    return _LazyDocDict(lambda lang: translator.get(key, lang))


class ValidationError(Exception):
    """
    Is being raised when config value passed can't be converted properly
    Must be raised with string, describing why value is incorrect
    It will be shown in .config, if user tries to set incorrect value
    """


class Validator:
    """
    Class used as validator of config value
    :param validator: Sync function, which raises `ValidationError` if passed
                      value is incorrect (with explanation) and returns converted
                      value if it is semantically correct.
                      ⚠️ If validator returns `None`, value will always be set to `None`
    :param doc: Docstrings for this validator as string, or dict in format:
                {
                    "en": "docstring",
                    "ru": "докстрингом",
                    "ua": "докстрінгом",
                    "de": "Dokumentation",
                }
                Use instrumental case with lowercase
    :param _internal_id: Do not pass anything here, or things will break
    """

    def __init__(
        self,
        validator: Callable,
        doc: str | dict | None = None,
        _internal_id: int | None = None,
    ):
        self.validate = validator

        if isinstance(doc, str):
            doc = {lang: doc for lang in SUPPORTED_LANGUAGES}

        self.doc = doc
        self.internal_id = _internal_id


class Boolean(Validator):
    """
    Any logical value to be passed
    `1`, `"1"` etc. will be automatically converted to bool
    """

    _TRUE_VALUES = frozenset(
        ("True", "true", "1", 1, True, "yes", "Yes", "on", "On", "y", "Y")
    )
    _FALSE_VALUES = frozenset(
        ("False", "false", "0", 0, False, "no", "No", "off", "Off", "n", "N")
    )
    _ALL_VALUES = _TRUE_VALUES | _FALSE_VALUES

    def __init__(self):
        super().__init__(
            self._validate,
            _lazy_doc("validators.boolean"),
            _internal_id="Boolean",
        )

    @staticmethod
    def _validate(value: ConfigAllowedTypes, /) -> bool:
        if value not in Boolean._ALL_VALUES:
            raise ValidationError("Passed value must be a boolean")

        return value in Boolean._TRUE_VALUES


class Integer(Validator):
    """
    Checks whether passed argument is an integer value
    :param digits: Digits quantity, which must be passed
    :param minimum: Minimal number to be passed
    :param maximum: Maximum number to be passed
    """

    def __init__(
        self,
        *,
        digits: int | None = None,
        minimum: int | None = None,
        maximum: int | None = None,
    ):
        sign_key = (
            "validators.positive"
            if minimum is not None and minimum == 0
            else (
                "validators.negative"
                if maximum is not None and maximum == 0
                else None
            )
        )

        def build_doc(lang: str) -> str:
            sign = translator.get(sign_key, lang) if sign_key else ""
            digits_text = (
                fmt(translator.get("validators.digits", lang), {"digits": digits})
                if digits is not None
                else ""
            )
            if minimum is not None and minimum != 0:
                if maximum is None and maximum != 0:
                    return translator.get("validators.integer_min", lang).format(
                        sign=sign, digits=digits_text, minimum=minimum
                    )
                return translator.get("validators.integer_range", lang).format(
                    sign=sign, digits=digits_text, minimum=minimum, maximum=maximum
                )
            if maximum is None and maximum != 0:
                return translator.get("validators.integer", lang).format(
                    sign=sign, digits=digits_text
                )
            return translator.get("validators.integer_max", lang).format(
                sign=sign, digits=digits_text, maximum=maximum
            )

        super().__init__(
            functools.partial(
                self._validate,
                digits=digits,
                minimum=minimum,
                maximum=maximum,
            ),
            _LazyDocDict(build_doc),
            _internal_id="Integer",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        digits: int,
        minimum: int,
        maximum: int,
    ) -> int | None:
        try:
            value = int(str(value).strip())
        except ValueError:
            raise ValidationError(f"Passed value ({value}) must be a number")

        if minimum is not None and value < minimum:
            raise ValidationError(f"Passed value ({value}) is lower than minimum one")

        if maximum is not None and value > maximum:
            raise ValidationError(f"Passed value ({value}) is greater than maximum one")

        if digits is not None and len(str(value)) != digits:
            raise ValidationError(
                f"The length of passed value ({value}) is incorrect "
                f"(Must be exactly {digits} digits)"
            )

        return value


class Choice(Validator):
    """
    Check whether entered value is in the allowed list
    :param possible_values: Allowed values to be passed to config param
    """

    def __init__(
        self,
        possible_values: list[ConfigAllowedTypes],
        /,
    ):
        super().__init__(
            functools.partial(self._validate, possible_values=possible_values),
            _lazy_doc(
                "validators.choice",
                possible=" / ".join(map(str, possible_values)),
            ),
            _internal_id="Choice",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        possible_values: list[ConfigAllowedTypes],
    ) -> ConfigAllowedTypes:
        if value not in possible_values:
            # "1" may come as int after `ast.literal_eval`, compare as strings too
            for possible in possible_values:
                if str(possible) == str(value):
                    return possible

            raise ValidationError(
                f"Passed value ({value}) is not one of the following:"
                f" {' / '.join(map(str, possible_values))}"
            )

        return value


class MultiChoice(Validator):
    """
    Check whether every entered value is in the allowed list
    :param possible_values: Allowed values to be passed to config param
    """

    def __init__(
        self,
        possible_values: list[ConfigAllowedTypes],
        /,
    ):
        possible = " / ".join(map(str, possible_values))
        super().__init__(
            functools.partial(self._validate, possible_values=possible_values),
            _lazy_doc("validators.multichoice", possible=possible),
            _internal_id="MultiChoice",
        )

    @staticmethod
    def _validate(
        value: list[ConfigAllowedTypes],
        /,
        *,
        possible_values: list[ConfigAllowedTypes],
    ) -> list[ConfigAllowedTypes]:
        if not isinstance(value, (list, tuple)):
            value = [value]

        value = list(value)
        for i, item in enumerate(value):
            if item not in possible_values:
                matches = [
                    possible
                    for possible in possible_values
                    if str(possible) == str(item)
                ]
                if not matches:
                    raise ValidationError(
                        f"One of passed values ({item}) is not one of the following:"
                        f" {' / '.join(map(str, possible_values))}"
                    )
                value[i] = matches[0]

        return list(set(value))


class Series(Validator):
    """
    Represents the series of value (simply `list`)
    :param separator: With which separator values must be separated
    :param validator: Internal validator for each sequence value
    :param min_len: Minimal number of series items to be passed
    :param max_len: Maximum number of series items to be passed
    :param fixed_len: Fixed number of series items to be passed
    """

    def __init__(
        self,
        validator: Validator | None = None,
        min_len: int | None = None,
        max_len: int | None = None,
        fixed_len: int | None = None,
    ):
        def build_doc(lang: str) -> str:
            if validator is not None:
                each_val = validator.doc.get(lang, validator.doc["en"])
                each_text = translator.get("validators.each", lang).format(
                    each=each_val
                )
            else:
                each_text = ""

            if fixed_len is not None:
                len_text = fmt(
                    translator.get("validators.fixed_len", lang),
                    {"fixed_len": fixed_len},
                )
            elif min_len is None:
                len_text = (
                    ""
                    if max_len is None
                    else fmt(
                        translator.get("validators.max_len", lang),
                        {"max_len": max_len},
                    )
                )
            elif max_len is not None:
                len_text = fmt(
                    translator.get("validators.len_range", lang),
                    {"min_len": min_len, "max_len": max_len},
                )
            else:
                len_text = fmt(
                    translator.get("validators.min_len", lang),
                    {"min_len": min_len},
                )

            return translator.get("validators.series", lang).format(
                each=each_text, len=len_text
            )

        super().__init__(
            functools.partial(
                self._validate,
                validator=validator,
                min_len=min_len,
                max_len=max_len,
                fixed_len=fixed_len,
            ),
            _LazyDocDict(build_doc),
            _internal_id="Series",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        validator: Validator | None = None,
        min_len: int | None = None,
        max_len: int | None = None,
        fixed_len: int | None = None,
    ) -> list[ConfigAllowedTypes]:
        if not isinstance(value, (list, tuple, set)):
            value = str(value).split(",")

        if isinstance(value, (tuple, set)):
            value = list(value)

        if min_len is not None and len(value) < min_len:
            raise ValidationError(
                f"Passed value ({value}) contains less than {min_len} items"
            )

        if max_len is not None and len(value) > max_len:
            raise ValidationError(
                f"Passed value ({value}) contains more than {max_len} items"
            )

        if fixed_len is not None and len(value) != fixed_len:
            raise ValidationError(
                f"Passed value ({value}) must contain exactly {fixed_len} items"
            )

        value = [item.strip() if isinstance(item, str) else item for item in value]

        if isinstance(validator, Validator):
            for i, item in enumerate(value):
                try:
                    value[i] = validator.validate(item)
                except ValidationError:
                    raise ValidationError(
                        f"Passed value ({value}) contains invalid item"
                        f" ({str(item).strip()}), which must be {validator.doc['en']}"
                    )

        value = list(filter(lambda x: x, value))

        return value


class Link(Validator):
    """Valid url must be specified"""

    def __init__(self):
        super().__init__(
            lambda value: self._validate(value),
            _lazy_doc("validators.link"),
            _internal_id="Link",
        )

    @staticmethod
    def _validate(value: ConfigAllowedTypes, /) -> str:
        try:
            if not utils.check_url(value):
                raise Exception("Invalid URL")
        except Exception:
            raise ValidationError(f"Passed value ({value}) is not a valid URL")

        return value


class String(Validator):
    """
    Checks for length of passed value and automatically converts it to string
    :param length: Exact length of string
    :param min_len: Minimal length of string
    :param max_len: Maximum length of string
    """

    def __init__(
        self,
        length: int | None = None,
        min_len: int | None = None,
        max_len: int | None = None,
    ):
        if length is not None:
            doc = _lazy_doc("validators.string_fixed_len", length=length)
        else:
            match True:
                case _ if min_len is None:
                    if max_len is None:
                        doc = _lazy_doc("validators.string")
                    else:
                        doc = _lazy_doc(
                            "validators.string_max_len", max_len=max_len
                        )
                case _ if max_len is not None:
                    doc = _lazy_doc(
                        "validators.string_len_range", min_len=min_len, max_len=max_len
                    )
                case _:
                    doc = _lazy_doc(
                        "validators.string_min_len", min_len=min_len
                    )

        super().__init__(
            functools.partial(
                self._validate,
                length=length,
                min_len=min_len,
                max_len=max_len,
            ),
            doc,
            _internal_id="String",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        length: int | None,
        min_len: int | None,
        max_len: int | None,
    ) -> str:
        if (
            isinstance(length, int)
            or isinstance(min_len, int)
            or isinstance(max_len, int)
        ):
            import grapheme

            grapheme_len = len(list(grapheme.graphemes(str(value))))
            if isinstance(length, int) and grapheme_len != length:
                raise ValidationError(
                    f"Passed value ({value}) must be a length of {length}"
                )

            if isinstance(min_len, int) and grapheme_len < min_len:
                raise ValidationError(
                    f"Passed value ({value}) must be a length of at least {min_len}"
                )

            if isinstance(max_len, int) and grapheme_len > max_len:
                raise ValidationError(
                    f"Passed value ({value}) must be a length of up to {max_len}"
                )

        return str(value)


class RegExp(Validator):
    """
    Checks if value matches the regex
    :param regex: Regex to match
    :param flags: Flags to pass to re.compile
    :param description: Description of regex
    """

    def __init__(
        self,
        regex: str,
        flags: re.RegexFlag | None = None,
        description: dict | str | None = None,
    ):
        if not flags:
            flags = 0

        try:
            re.compile(regex, flags=flags)
        except re.error as e:
            raise Exception(f"{regex} is not a valid regex") from e

        if description is None:
            doc = _lazy_doc("validators.regex", regex=regex)
        else:
            if isinstance(description, str):
                doc = {"en": description}
            else:
                doc = description

        super().__init__(
            functools.partial(self._validate, regex=regex, flags=flags),
            doc,
            _internal_id="RegExp",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        regex: str,
        flags: re.RegexFlag | None,
    ) -> str:
        if not re.match(regex, str(value), flags=flags):
            raise ValidationError(f"Passed value ({value}) must follow pattern {regex}")

        return str(value)


class Float(Validator):
    """
    Checks whether passed argument is a float value
    :param minimum: Minimal number to be passed
    :param maximum: Maximum number to be passed
    """

    def __init__(
        self,
        minimum: float | None = None,
        maximum: float | None = None,
    ):
        sign_key = (
            "validators.positive"
            if minimum is not None and minimum == 0
            else (
                "validators.negative"
                if maximum is not None and maximum == 0
                else None
            )
        )

        def build_doc(lang: str) -> str:
            sign = translator.get(sign_key, lang) if sign_key else ""
            if minimum is not None and minimum != 0:
                if maximum is None and maximum != 0:
                    return translator.get("validators.float_min", lang).format(
                        sign=sign, minimum=minimum
                    )
                return translator.get("validators.float_range", lang).format(
                    sign=sign, minimum=minimum, maximum=maximum
                )
            if maximum is None and maximum != 0:
                return translator.get("validators.float", lang).format(sign=sign)
            return translator.get("validators.float_max", lang).format(
                sign=sign, maximum=maximum
            )

        super().__init__(
            functools.partial(
                self._validate,
                minimum=minimum,
                maximum=maximum,
            ),
            _LazyDocDict(build_doc),
            _internal_id="Float",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        minimum: float | None = None,
        maximum: float | None = None,
    ) -> float:
        try:
            value = float(str(value).strip().replace(",", "."))
        except ValueError:
            raise ValidationError(f"Passed value ({value}) must be a float")

        if minimum is not None and value < minimum:
            raise ValidationError(f"Passed value ({value}) is lower than minimum one")

        if maximum is not None and value > maximum:
            raise ValidationError(f"Passed value ({value}) is greater than maximum one")

        return value


class TelegramID(Validator):
    def __init__(self):
        super().__init__(
            self._validate,
            "Telegram ID",
            _internal_id="TelegramID",
        )

    @staticmethod
    def _validate(value: ConfigAllowedTypes, /) -> int:
        e = ValidationError(f"Passed value ({value}) is not a valid telegram id")

        try:
            value = int(str(value).strip())
        except Exception:
            raise e

        if str(value).startswith("-100"):
            value = int(str(value)[4:])

        if value > 2**64 - 1 or value < 0:
            raise e

        return value


class Union(Validator):
    def __init__(self, *validators):
        def build_doc(lang: str) -> str:
            text = translator.get("validators.union", lang)
            for validator in validators:
                vdoc = validator.doc.get(lang, validator.doc["en"])
                text += f"- {vdoc[0].upper() + vdoc[1:]}\n"
            return text.strip()

        super().__init__(
            functools.partial(self._validate, validators=validators),
            _LazyDocDict(build_doc),
            _internal_id="Union",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        validators: list,
    ) -> ConfigAllowedTypes:
        for validator in validators:
            try:
                return validator.validate(value)
            except ValidationError:
                pass

        raise ValidationError(f"Passed value ({value}) is not valid")


class NoneType(Validator):
    def __init__(self):
        super().__init__(
            self._validate,
            _lazy_doc("validators.empty"),
            _internal_id="NoneType",
        )

    @staticmethod
    def _validate(value: ConfigAllowedTypes, /) -> None:
        if value:
            raise ValidationError(f"Passed value ({value}) is not None")

        return None


class Hidden(Validator):
    def __init__(self, validator: Validator | None = None):
        if not validator:
            validator = String()

        super().__init__(
            functools.partial(self._validate, validator=validator),
            validator.doc,
            _internal_id="Hidden",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        validator: Validator,
    ) -> ConfigAllowedTypes:
        return validator.validate(value)


class Emoji(Validator):
    """
    Checks whether passed argument is a valid emoji
    :param quantity: Number of emojis to be passed
    :param min_len: Minimum number of emojis
    :param max_len: Maximum number of emojis
    """

    def __init__(
        self,
        length: int | None = None,
        min_len: int | None = None,
        max_len: int | None = None,
    ):
        match True:
            case _ if length is not None:
                doc = _lazy_doc("validators.emoji_fixed_len", length=length)
            case _ if min_len is not None and max_len is not None:
                doc = _lazy_doc(
                    "validators.emoji_len_range", min_len=min_len, max_len=max_len
                )
            case _ if min_len is not None:
                doc = _lazy_doc("validators.emoji_min_len", min_len=min_len)
            case _ if max_len is not None:
                doc = _lazy_doc("validators.emoji_max_len", max_len=max_len)
            case _:
                doc = _lazy_doc("validators.emoji")

        super().__init__(
            functools.partial(
                self._validate,
                length=length,
                min_len=min_len,
                max_len=max_len,
            ),
            doc,
            _internal_id="Emoji",
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        length: int | None,
        min_len: int | None,
        max_len: int | None,
    ) -> str:
        import grapheme

        value = str(value)
        graphemes = list(grapheme.graphemes(value))
        passed_length = len(graphemes)

        if length is not None and passed_length != length:
            raise ValidationError(f"Passed value ({value}) is not {length} emojis long")

        if (
            min_len is not None
            and max_len is not None
            and (passed_length < min_len or passed_length > max_len)
        ):
            raise ValidationError(
                f"Passed value ({value}) is not between {min_len} and {max_len} emojis"
                " long"
            )

        if min_len is not None and passed_length < min_len:
            raise ValidationError(
                f"Passed value ({value}) is not at least {min_len} emojis long"
            )

        if max_len is not None and passed_length > max_len:
            raise ValidationError(
                f"Passed value ({value}) is not no more than {max_len} emojis long"
            )

        allowed_emojis = _get_allowed_emojis()
        if any(em not in allowed_emojis for em in graphemes):
            raise ValidationError(
                f"Passed value ({value}) is not a valid string with emojis"
            )

        return value


class EntityLike(RegExp):
    def __init__(self):
        super().__init__(
            regex=r"^(?:-?\d+|(?:@|https?://t\.me/)?(?:[a-zA-Z0-9_]{5,32}|[a-zA-Z0-9_]{1,32}\?[a-zA-Z0-9_]{1,32}))$",
            description=_lazy_doc("validators.entity_like"),
        )

    @staticmethod
    def _validate(
        value: ConfigAllowedTypes,
        /,
        *,
        regex: str,
        flags: re.RegexFlag | None,
    ) -> str | int:
        value = RegExp._validate(value, regex=regex, flags=flags)

        if value.lstrip("-").isdigit():
            if value.startswith("-100") and len(value) > 4:
                value = value[4:]

            return int(value)

        value = re.sub(r"^https?://t\.me/", "", value)

        if not value.startswith("@"):
            value = f"@{value}"

        return value


class RandomLinkList(list):
    def __str__(self):
        import random

        if not self:
            return ""
        return str(random.choice(self))

    def __bytes__(self):
        return str(self).encode("utf-8")

    def __repr__(self):
        return super().__repr__()


class RandomLink(Series):
    def __init__(self):
        super().__init__(validator=Link(), min_len=1)
        self.internal_id = "Series"
        self.doc = {
            "en": "A list of links, one of which will be chosen randomly",
            "ru": "Список ссылок, одна из которых будет выбрана случайным образом",
        }

    @staticmethod
    def _validate(value: ConfigAllowedTypes, /, **kwargs) -> RandomLinkList:
        val_args = kwargs.copy()
        if "validator" not in val_args:
            val_args["validator"] = Link()
        if "min_len" not in val_args:
            val_args["min_len"] = 1

        clean_list = Series._validate(value, **val_args)
        return RandomLinkList(clean_list)
