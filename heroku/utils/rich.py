import base64
import contextlib
import copy
import html
import threading

_RAW_WIRE_LOCAL = threading.local()


def _raw_wire_state() -> tuple[dict[int, int], dict[int, int]]:
    counts = getattr(_RAW_WIRE_LOCAL, "counts", None)
    if counts is None:
        counts = {}
        _RAW_WIRE_LOCAL.counts = counts
    empty_fallback = getattr(_RAW_WIRE_LOCAL, "empty_fallback", None)
    if empty_fallback is None:
        empty_fallback = {}
        _RAW_WIRE_LOCAL.empty_fallback = empty_fallback
    return counts, empty_fallback


@contextlib.contextmanager
def _raw_wire_context(obj, *, fallback_empty_message: bool = False):
    counts, empty_fallback = _raw_wire_state()
    obj_id = id(obj)
    counts[obj_id] = counts.get(obj_id, 0) + 1
    if fallback_empty_message:
        empty_fallback[obj_id] = empty_fallback.get(obj_id, 0) + 1
    try:
        yield
    finally:
        remaining = counts.get(obj_id, 1) - 1
        if remaining > 0:
            counts[obj_id] = remaining
        else:
            counts.pop(obj_id, None)
        if fallback_empty_message:
            fb_remaining = empty_fallback.get(obj_id, 1) - 1
            if fb_remaining > 0:
                empty_fallback[obj_id] = fb_remaining
            else:
                empty_fallback.pop(obj_id, None)


def _is_raw_wire(obj) -> bool:
    counts = getattr(_RAW_WIRE_LOCAL, "counts", None)
    return bool(counts and counts.get(id(obj)))


def _use_empty_message_fallback(obj) -> bool:
    empty_fallback = getattr(_RAW_WIRE_LOCAL, "empty_fallback", None)
    return bool(empty_fallback and empty_fallback.get(id(obj)))


def _escape(value) -> str:
    return html.escape(str(value), quote=False)


def _attribute(value) -> str:
    return html.escape(str(value), quote=True)


def _plain_text(value) -> str:
    if value is None:
        return ""
    if isinstance(value, str):
        return value

    name = type(value).__name__
    if name == "TextEmpty":
        return ""
    if name in {"TextPlain", "TextWithEntities"}:
        text = getattr(value, "text", "")
        return "" if text is None else str(text)
    if name == "TextConcat":
        return "".join(_plain_text(item) for item in getattr(value, "texts", ()))
    if name == "TextCustomEmoji":
        alt = getattr(value, "alt", "")
        return "" if alt is None else str(alt)
    if name == "TextMath":
        source = getattr(value, "source", "")
        return "" if source is None else str(source)
    if name == "TextImage":
        return ""

    nested = getattr(value, "text", None)
    if nested is not None:
        return _plain_text(nested)
    source = getattr(value, "source", None)
    if source is not None:
        return str(source)
    return ""


def _text(value) -> str:
    if value is None:
        return ""
    if isinstance(value, str):
        return _escape(value)

    name = type(value).__name__
    if name == "TextEmpty":
        return ""
    if name == "TextPlain":
        text = getattr(value, "text", "")
        return _escape("" if text is None else text).replace("\n", "<br>")
    if name == "TextConcat":
        return "".join(_text(item) for item in getattr(value, "texts", []))
    if name == "TextWithEntities":
        text = getattr(value, "text", "")
        return _escape("" if text is None else text)

    tags = {
        "TextBold": ("<b>", "</b>"),
        "TextItalic": ("<i>", "</i>"),
        "TextUnderline": ("<u>", "</u>"),
        "TextStrike": ("<s>", "</s>"),
        "TextFixed": ("<code>", "</code>"),
        "TextSubscript": ("<sub>", "</sub>"),
        "TextSuperscript": ("<sup>", "</sup>"),
        "TextMarked": ("<mark>", "</mark>"),
        "TextSpoiler": ("<tg-spoiler>", "</tg-spoiler>"),
    }
    if name in tags:
        start, end = tags[name]
        return start + _text(getattr(value, "text", None)) + end

    if name in {"TextUrl", "TextAutoUrl"}:
        raw_url = getattr(value, "url", None)
        url = str(raw_url) if raw_url else _plain_text(getattr(value, "text", None))
        return f'<a href="{_attribute(url)}">{_text(getattr(value, "text", None))}</a>'
    if name in {"TextEmail", "TextAutoEmail"}:
        raw_email = getattr(value, "email", None)
        email = str(raw_email) if raw_email else _plain_text(getattr(value, "text", None))
        href = email if email.lower().startswith("mailto:") else f"mailto:{email}"
        return f'<a href="{_attribute(href)}">{_text(getattr(value, "text", None))}</a>'
    if name in {"TextPhone", "TextAutoPhone"}:
        raw_phone = getattr(value, "phone", None)
        phone = str(raw_phone) if raw_phone else _plain_text(getattr(value, "text", None))
        href = phone if phone.lower().startswith("tel:") else f"tel:{phone}"
        return f'<a href="{_attribute(href)}">{_text(getattr(value, "text", None))}</a>'
    if name == "TextMentionName":
        user_id = getattr(value, "user_id", "")
        return (
            f'<a href="tg://user?id={_attribute("" if user_id is None else user_id)}">'
            f'{_text(getattr(value, "text", None))}</a>'
        )
    if name == "TextMention":
        return _text(getattr(value, "text", None))
    if name in {"TextHashtag", "TextCashtag", "TextBotCommand", "TextBankCard", "TextTonAddress"}:
        return _text(getattr(value, "text", None))
    if name == "TextCustomEmoji":
        document_id = getattr(value, "document_id", "")
        alt = getattr(value, "alt", "")
        return (
            f'<tg-emoji emoji-id={_attribute("" if document_id is None else document_id)}>'
            f'{_escape("" if alt is None else alt)}</tg-emoji>'
        )
    if name == "TextImage":
        document_id = getattr(value, "document_id", "")
        return f'<i>[image:{_attribute("" if document_id is None else document_id)}]</i>'
    if name == "TextMath":
        source = getattr(value, "source", "")
        return f"<tg-math-block>{_escape('' if source is None else source)}</tg-math-block>"
    if name == "TextDate":
        date_value = getattr(value, "date", None)
        attributes = [f'date="{_attribute("" if date_value is None else date_value)}"']
        for field, tag in (
            ("relative", "relative"),
            ("short_time", "short-time"),
            ("long_time", "long-time"),
            ("short_date", "short-date"),
            ("long_date", "long-date"),
            ("day_of_week", "day-of-week"),
        ):
            if getattr(value, field, False):
                attributes.append(tag)
        return f'<date {" ".join(attributes)}>{_text(getattr(value, "text", None))}</date>'
    if name == "TextAnchor":
        anchor_name = getattr(value, "name", "")
        return f'<a name="{_attribute("" if anchor_name is None else anchor_name)}">{_text(getattr(value, "text", None))}</a>'
    if name == "TextDiff":
        return _text(getattr(value, "text", None))
    if name == "TextButton":
        return _text(getattr(value, "text", None))

    nested = getattr(value, "text", None)
    if nested is not None:
        return _text(nested)
    source = getattr(value, "source", "")
    return _escape("" if source is None else source)


def _caption(value) -> str:
    if value is None:
        return ""
    if type(value).__name__ == "PageCaption" or hasattr(value, "credit"):
        text = _text(getattr(value, "text", None))
        credit = _text(getattr(value, "credit", None))
        if credit:
            return f"{text}<cite>{credit}</cite>" if text else f"<cite>{credit}</cite>"
        return text
    return _text(value)


def _media(name: str, value) -> str:
    media_id = getattr(value, f"{name}_id", "")
    caption = _caption(getattr(value, "caption", None))
    marker = f"<i>[{name}:{_attribute(media_id)}]</i>"
    return marker + caption


def _list_item(value) -> str:
    name = type(value).__name__
    if name in {"PageListItemBlocks", "PageListOrderedItemBlocks"}:
        text = "".join(_block(item) for item in getattr(value, "blocks", []))
    else:
        text = _text(getattr(value, "text", None))
    if getattr(value, "checkbox", False):
        text = ("[x] " if getattr(value, "checked", False) else "[ ] ") + text
    attributes = []
    if name in {"PageListOrderedItemBlocks", "PageListOrderedItemText"}:
        item_value = getattr(value, "value", None)
        if item_value is None:
            item_value = getattr(value, "num", None)
        if item_value is not None:
            attributes.append(f' value="{_attribute(item_value)}"')
        item_type = getattr(value, "type", None)
        if item_type:
            attributes.append(f' type="{_attribute(item_type)}"')
    return f"<li{''.join(attributes)}>{text}</li>"


def _table_cell(value) -> str:
    tag = "th" if getattr(value, "header", False) else "td"
    attributes = []
    for field, attribute in (("colspan", "colspan"), ("rowspan", "rowspan")):
        value_ = getattr(value, field, None)
        if value_:
            attributes.append(f' {attribute}="{_attribute(value_)}"')
    if getattr(value, "align_center", False):
        attributes.append(' align="center"')
    elif getattr(value, "align_right", False):
        attributes.append(' align="right"')
    return f"<{tag}{''.join(attributes)}>{_text(getattr(value, 'text', None))}</{tag}>"


def _button(value) -> str:
    text = _text(getattr(value, "text", None))
    button_type = getattr(value, "type", None)
    type_name = type(button_type).__name__
    attributes = []
    if type_name == "InlineButtonTypeUrl":
        attributes = ["type=\"url\"", f"url=\"{_attribute(getattr(button_type, 'url', ''))}\""]
    elif type_name == "InlineButtonTypeCallback":
        data = getattr(button_type, "data", b"")
        if isinstance(data, (bytes, bytearray, memoryview)):
            data = base64.urlsafe_b64encode(bytes(data)).decode()
        attributes = ["type=\"callback_data\"", f"data=\"{_attribute(data)}\""]
    elif type_name == "InlineButtonTypeSwitchInline":
        query = _attribute(getattr(button_type, "query", ""))
        tag = "switch_inline_query_current_chat" if getattr(button_type, "same_peer", False) else "switch_inline_query"
        attributes = [f"type=\"{tag}\"", f"query=\"{query}\""]
    elif type_name == "InlineButtonTypeWebView":
        attributes = ["type=\"web_app\"", f"url=\"{_attribute(getattr(button_type, 'url', ''))}\""]
    elif type_name == "InlineButtonTypeCopy":
        attributes = ["type=\"copy_text\"", f"text=\"{_attribute(getattr(button_type, 'copy_text', ''))}\""]
    elif type_name in {"InlineButtonTypeUrlAuth", "InputInlineButtonTypeUrlAuth"}:
        attributes = ["type=\"login_url\"", f"url=\"{_attribute(getattr(button_type, 'url', ''))}\""]
    elif type_name == "InlineButtonTypeUserProfile":
        user_id = getattr(button_type, "user_id", None)
        attributes = [
            'type="url"',
            f'url="tg://user?id={_attribute("" if user_id is None else user_id)}"',
        ]
    elif type_name == "InputInlineButtonTypeUserProfile":
        user = getattr(button_type, "user_id", None)
        user_id = user if isinstance(user, int) else getattr(user, "user_id", None)
        if user_id is not None:
            attributes = ['type="url"', f'url="tg://user?id={_attribute(user_id)}"']
        else:
            attributes = ['type="disabled"']
    else:
        attributes = ["type=\"disabled\""]
    style = getattr(getattr(value, "style", None), "__dict__", {})
    for key in ("bg_primary", "bg_danger", "bg_success", "link"):
        if style.get(key):
            attributes.append(f"style=\"{key.removeprefix('bg_')}\"")
            break
    return f"<tg-button {' '.join(attributes)}>{text}</tg-button>"


def _block(value) -> str:
    if value is None:
        return ""

    name = type(value).__name__
    text = _text(getattr(value, "text", None))
    simple = {
        "PageBlockTitle": "h1",
        "PageBlockSubtitle": "h2",
        "PageBlockHeading1": "h1",
        "PageBlockHeading2": "h2",
        "PageBlockHeading3": "h3",
        "PageBlockHeading4": "h4",
        "PageBlockHeading5": "h5",
        "PageBlockHeading6": "h6",
        "PageBlockHeader": "h3",
        "PageBlockSubheader": "h4",
        "PageBlockKicker": None,
        "PageBlockParagraph": None,
        "PageBlockFooter": "footer",
    }
    if name in simple:
        tag = simple[name]
        return text if tag is None else f"<{tag}>{text}</{tag}>"
    if name == "PageBlockPreformatted":
        language = _attribute(getattr(value, "language", ""))
        return f'<pre><code class="language-{language}">{text.replace("<br>", chr(10))}</code></pre>'
    if name == "PageBlockDivider":
        return "<hr>"
    if name == "PageBlockAnchor":
        return f'<a name="{_attribute(getattr(value, "name", ""))}"></a>'
    if name in {"PageBlockBlockquote", "PageBlockPullquote"}:
        caption = _caption(getattr(value, "caption", None))
        return f"<blockquote>{text}{f'<cite>{caption}</cite>' if caption else ''}</blockquote>"
    if name == "PageBlockBlockquoteBlocks":
        blocks = "".join(_block(item) for item in getattr(value, "blocks", []))
        caption = _caption(getattr(value, "caption", None))
        return f"<blockquote>{blocks}{f'<cite>{caption}</cite>' if caption else ''}</blockquote>"
    if name in {"PageBlockPhoto", "PageBlockVideo", "PageBlockAudio", "PageBlockDocument"}:
        return _media(name.removeprefix("PageBlock").lower(), value)
    if name in {"PageBlockMap", "InputPageBlockMap"}:
        return _caption(getattr(value, "caption", None))
    if name == "PageBlockButtonRow":
        buttons = "".join(_button(item) for item in getattr(value, "buttons", []))
        return f"<tg-button-row>{buttons}</tg-button-row>"
    if name in {"PageBlockCollage", "PageBlockSlideshow"}:
        return "".join(_block(item) for item in getattr(value, "items", [])) + _caption(getattr(value, "caption", None))
    if name == "PageBlockTable":
        title = _text(getattr(value, "title", None)) if getattr(value, "title", None) else ""
        rows = "".join(
            "<tr>" + "".join(_table_cell(cell) for cell in getattr(row, "cells", [])) + "</tr>"
            for row in getattr(value, "rows", [])
        )
        return title + ("\n" if title else "") + f"<table>{rows}</table>"
    if name in {"PageBlockList", "PageBlockOrderedList"}:
        tag = "ol" if name.endswith("OrderedList") else "ul"
        attributes = ""
        if tag == "ol":
            if getattr(value, "reversed", False):
                attributes += " reversed"
            if getattr(value, "start", None) is not None:
                attributes += f' start="{_attribute(value.start)}"'
            if getattr(value, "type", None):
                attributes += f' type="{_attribute(value.type)}"'
        items = "".join(_list_item(item) for item in getattr(value, "items", []))
        return f"<{tag}{attributes}>{items}</{tag}>"
    if name == "PageBlockDetails":
        title = _text(getattr(value, "title", None))
        blocks = "".join(_block(item) for item in getattr(value, "blocks", []))
        open_attr = " open" if getattr(value, "open", False) else ""
        return f"<details{open_attr}><summary>{title}</summary>{blocks}</details>"
    if name == "PageBlockMath":
        source = getattr(value, "source", "")
        return f"<tg-math-block>{_escape('' if source is None else source)}</tg-math-block>"
    if name == "PageBlockThinking":
        return f"<tg-thinking>{text}</tg-thinking>"
    if name == "PageBlockEmbed":
        url = getattr(value, "url", None)
        html_content = getattr(value, "html", None)
        if url:
            body = f'<a href="{_attribute(url)}">{_escape(html_content or url)}</a>'
        else:
            body = _escape(html_content or "[embed]")
        return body + _caption(getattr(value, "caption", None))
    if name == "PageBlockEmbedPost":
        return "".join(_block(item) for item in getattr(value, "blocks", [])) + _caption(getattr(value, "caption", None))
    if name == "PageBlockRelatedArticles":
        return _text(getattr(value, "title", None))
    if name == "PageBlockAuthorDate":
        return _text(getattr(value, "author", None))
    if name in {"PageBlockChannel", "PageBlockCover", "PageBlockUnsupported"}:
        return f"<i>[{_escape(name)}]</i>"
    nested = getattr(value, "blocks", None)
    if nested is not None:
        return "".join(_block(item) for item in nested)
    return text if text else f"<i>[{_escape(name)}]</i>"


def rich_message_to_html(rich_message) -> str:
    if rich_message is None:
        return ""
    return "\n".join(
        rendered
        for rendered in (_block(item) for item in getattr(rich_message, "blocks", []))
        if rendered
    )


def rich_output_block_to_input(block):
    from herokutl.tl.types import (
        InputGeoPoint,
        InputGeoPointEmpty,
        InputPageBlockMap,
    )

    block = copy.deepcopy(block)
    if type(block).__name__ == "PageBlockMap":
        geo = block.geo
        if type(geo).__name__ == "GeoPoint":
            geo = InputGeoPoint(
                lat=geo.lat,
                long=geo.long,
                accuracy_radius=geo.accuracy_radius,
            )
        else:
            geo = InputGeoPointEmpty()
        return InputPageBlockMap(
            geo=geo,
            zoom=block.zoom,
            w=block.w,
            h=block.h,
            caption=block.caption,
        )

    for field in ("blocks", "items"):
        value = getattr(block, field, None)
        if isinstance(value, list):
            setattr(
                block,
                field,
                [rich_output_block_to_input(item) for item in value],
            )
    return block


def rich_output_to_input(rich_message):
    if type(rich_message).__name__ != "RichMessage":
        return rich_message

    from herokutl import utils as tl_utils
    from herokutl.tl.types import InputRichMessage

    photos = [
        tl_utils.get_input_photo(photo)
        for photo in getattr(rich_message, "photos", [])
    ]
    documents = [
        tl_utils.get_input_document(document)
        for document in getattr(rich_message, "documents", [])
    ]
    return InputRichMessage(
        blocks=[
            rich_output_block_to_input(block)
            for block in getattr(rich_message, "blocks", [])
        ],
        rtl=getattr(rich_message, "rtl", None),
        photos=photos,
        documents=documents,
    )


async def build_short_sent_message(
    client,
    request,
    result,
    input_entity,
    *,
    rich_message=None,
):
    from herokutl.tl import types

    reply_to = request.reply_to
    if isinstance(reply_to, types.InputReplyToMessage):
        quote_text = getattr(reply_to, "quote_text", None)
        quote_rich = getattr(reply_to, "quote_rich", None)
        reply_to_peer_id = getattr(reply_to, "reply_to_peer_id", None)
        reply_to = types.MessageReplyHeader(
            reply_to_msg_id=reply_to.reply_to_msg_id,
            reply_to_peer_id=(
                await client._get_peer(reply_to_peer_id)
                if reply_to_peer_id is not None
                else None
            ),
            reply_to_top_id=reply_to.top_msg_id,
            forum_topic=reply_to.top_msg_id is not None,
            quote=bool(quote_text or quote_rich),
            quote_text=quote_text,
            quote_entities=reply_to.quote_entities,
            quote_offset=reply_to.quote_offset,
            todo_item_id=reply_to.todo_item_id,
            poll_option=reply_to.poll_option,
            quote_rich=quote_rich,
        )
    elif isinstance(reply_to, types.InputReplyToStory):
        reply_to = types.MessageReplyStoryHeader(
            peer=await client._get_peer(reply_to.peer),
            story_id=reply_to.story_id,
        )
    elif not isinstance(
        reply_to, (types.MessageReplyHeader, types.MessageReplyStoryHeader)
    ):
        reply_to = None
    rich_obj = getattr(result, "rich_message", None)
    if rich_obj is None and isinstance(rich_message, types.RichMessage):
        rich_obj = rich_message
    msg = types.Message(
        id=result.id,
        peer_id=await client._get_peer(input_entity),
        message=request.message,
        date=result.date,
        out=result.out,
        silent=request.silent,
        media=result.media,
        entities=result.entities,
        reply_markup=request.reply_markup,
        ttl_period=result.ttl_period,
        reply_to=reply_to,
        rich_message=rich_obj,
    )
    msg._finish_init(client, {}, input_entity)
    return msg


def install_rich_message_support():
    from herokutl.tl import types as tl_types
    from herokutl.tl.custom.message import Message

    if getattr(Message, "_heroku_rich_message_support", False):
        return

    original_text = Message.text
    original_raw_text = Message.raw_text
    patched_message_cls = tl_types.Message
    original_bytes = patched_message_cls._bytes
    original_to_dict = patched_message_cls.to_dict

    def get_message(self):
        native = getattr(self, "_heroku_rich_message_native", None)
        if _is_raw_wire(self):
            raw_text = getattr(self, "_heroku_message_text", None)
            if (
                raw_text is None
                and native is not None
                and _use_empty_message_fallback(self)
            ):
                return ""
            return raw_text
        if native is not None:
            return rich_message_to_html(native)
        return getattr(self, "_heroku_message_text", None)

    def set_message(self, value):
        self._heroku_message_text = value
        self._heroku_rich_message_native = None

    def get_rich_message(self):
        native = getattr(self, "_heroku_rich_message_native", None)
        if _is_raw_wire(self):
            return native
        return rich_message_to_html(native) if native is not None else None

    def set_rich_message(self, value):
        if isinstance(value, str):
            native = getattr(self, "_heroku_rich_message_native", None)
            if native is not None and value == rich_message_to_html(native):
                return
            self._heroku_rich_message_native = None
            return
        self._heroku_rich_message_native = value

    def get_text(self):
        if getattr(self, "_heroku_rich_message_native", None) is not None:
            return get_rich_message(self)
        return original_text.fget(self)

    def set_text(self, value):
        original_text.fset(self, value)

    def get_raw_text(self):
        if getattr(self, "_heroku_rich_message_native", None) is not None:
            return get_rich_message(self)
        return original_raw_text.fget(self)

    def set_raw_text(self, value):
        original_raw_text.fset(self, value)

    def get_rich_message_entity(self):
        return getattr(self, "_heroku_rich_message_native", None)

    def patched_bytes(self):
        with _raw_wire_context(self, fallback_empty_message=True):
            return original_bytes(self)

    def patched_to_dict(self):
        with _raw_wire_context(self):
            return original_to_dict(self)

    Message.message = property(get_message, set_message)
    Message.rich_message = property(get_rich_message, set_rich_message)
    Message.text = property(get_text, set_text)
    Message.raw_text = property(get_raw_text, set_raw_text)
    Message.rich_message_entity = property(get_rich_message_entity)
    patched_message_cls._bytes = patched_bytes
    patched_message_cls.to_dict = patched_to_dict
    Message._heroku_rich_message_support = True


install_rich_message_support()
