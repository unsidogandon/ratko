# ©️ Codrago, 2024-2030
# This file is a part of Heroku Userbot
# 🌐 https://github.com/coddrago/Heroku
# You can redistribute it and/or modify it under the terms of the GNU AGPLv3
# 🔑 https://www.gnu.org/licenses/agpl-3.0.html

import typing

custom_placeholders = {}


def register_placeholder(
    placeholder: str,
    callback: typing.Callable,
    description: str | None = None,
):
    """
    Register placeholder
    """
    module_name = callback.__self__.__class__.__name__
    module_instance = callback.__self__
    custom_placeholders[placeholder] = {
        "module_name": module_name,
        "module_instance": module_instance,
        "callback": callback,
        "description": description,
        "placeholder_name": placeholder,
    }
    return True


async def get_placeholder(placeholder: str, data: dict | None = None):
    """
    Returns placeholder data
    """
    callback = custom_placeholders[placeholder]["callback"]
    try:
        callback_data = str(await callback(data))
    except Exception:
        callback_data = str(await callback())
    return callback_data


async def get_placeholders(data, custom_message):
    """
    Returns placeholders if it is in custom_message
    """
    if custom_message is None:
        return data
    for placeholder in custom_placeholders.values():
        if f"{{{placeholder['placeholder_name']}}}" in custom_message:
            data[placeholder["placeholder_name"]] = await get_placeholder(
                placeholder["placeholder_name"], data
            )
    return data


_DEFAULT_COMMAND_EMOJI = "<tg-emoji emoji-id=5197195523794157505>▫️</tg-emoji>"


def unregister_placeholders(module_name: str | typing.Any) -> bool:
    """
    Removes placeholders by module_name or module instance
    """
    placeholders_to_remove = []
    is_str = isinstance(module_name, str)
    for placeholder_name, placeholder_data in list(custom_placeholders.items()):
        if is_str:
            if placeholder_data.get("module_name") == module_name:
                placeholders_to_remove.append(placeholder_name)
        else:
            inst = placeholder_data.get("module_instance")
            if inst is module_name or (
                inst is None
                and placeholder_data.get("module_name")
                == module_name.__class__.__name__
            ):
                placeholders_to_remove.append(placeholder_name)
    for placeholder_name in placeholders_to_remove:
        custom_placeholders.pop(placeholder_name, None)
    return True


def config_placeholders():
    """
    Return placeholders list for config
    """
    result = []
    for placeholder_name, placeholder_data in custom_placeholders.items():
        result.append(
            f"{{{placeholder_name}}} - {placeholder_data.get('description') if placeholder_data.get('description') is not None else 'No docs'}"
        )
    if result == []:
        return None
    else:
        return "\n".join(result)


def module_placeholders(module_name: str) -> list[str]:
    """
    Return placeholder names registered by module
    """
    result = []
    for placeholder_name, placeholder_data in custom_placeholders.items():
        if placeholder_data.get("module_name") == module_name:
            result.append(placeholder_name)
    return result


def help_placeholders(module_name, self):
    """
    Return placeholders list for help
    """
    db = getattr(self, "db", None) or getattr(self, "_db", None)
    help_cfg = db.get("Help", "__config__", None) if db is not None else None
    emoji = (
        help_cfg.get("command_emoji")
        if isinstance(help_cfg, dict)
        else None
    )
    if not emoji:
        mod_cfg = getattr(self, "config", None)
        if isinstance(mod_cfg, dict):
            emoji = mod_cfg.get("command_emoji")
    emoji = str(emoji) if emoji else _DEFAULT_COMMAND_EMOJI

    result = []
    for placeholder_name, placeholder_data in list(custom_placeholders.items()):
        if placeholder_data.get("module_name") == module_name:
            description = placeholder_data.get("description")
            if description is not None:
                result.append(f"{emoji} {{{placeholder_name}}} - {description}")
            else:
                result.append(f"{emoji} {{{placeholder_name}}} - No docs")
    return result


def debug_placeholders():
    """
    Just for debug purposes
    """
    return custom_placeholders
