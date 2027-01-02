"""Loads and registers modules"""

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

import ast
import asyncio
import contextlib
import difflib
import functools
import hashlib
import importlib
import importlib.metadata
import inspect
import io
import logging
import os
import re
import shutil
import sys
import time
import typing
from collections import ChainMap
from importlib.machinery import ModuleSpec
from pathlib import Path
from urllib.parse import urlparse

from herokutl.tl.custom import Message
from herokutl.errors.common import ScamDetectionError
from herokutl.errors.rpcerrorlist import MediaCaptionTooLongError
from herokutl.tl.functions.channels import JoinChannelRequest
from herokutl.tl.types import Channel, InputMediaWebPage

from .. import loader, main, utils
from .._internal import fetch_text
from .._local_storage import RemoteStorage
from ..inline.types import InlineCall
from ..types import CoreOverwriteError, CoreUnloadError

logger = logging.getLogger(__name__)

DEFAULT_MODULES_REPO = "https://raw.githubusercontent.com/unsidogandon/ratko/main"
LEGACY_MODULES_REPO = "https://raw.githubusercontent.com/coddrago/modules/main"


class FakeOne:
    def __eq__(self, other):
        return other == -1 or isinstance(other, FakeOne)

    def __bool__(self):
        return False


MODULE_LOADING_FORBIDDEN = FakeOne()
MODULE_LOADING_FAILED = 0
MODULE_LOADING_SUCCESS = 1


class ModuleInstallError(RuntimeError):
    """Raised when an external module install fails after download."""


@loader.tds
class LoaderMod(loader.Module):
    """Loads modules"""

    strings = {
        "name": "Loader",
    }

    def __init__(self):
        self.fully_loaded = False
        self._secure_boot = False
        self._skip_update_modules = False
        self._links_cache = {}
        self._storage: RemoteStorage = None
        self._autosave_ticks = 0

        self.config = loader.ModuleConfig(
            loader.ConfigValue(
                "MODULES_REPO",
                DEFAULT_MODULES_REPO,
                lambda: self.strings["repo_config_doc"],
                validator=loader.validators.Link(),
            ),
            loader.ConfigValue(
                "ADDITIONAL_REPOS",
                [],
                lambda: self.strings["add_repo_config_doc"],
                validator=loader.validators.Series(validator=loader.validators.Link()),
            ),
            loader.ConfigValue(
                "auto_update_modules",
                False,
                "Re-download and re-install modules installed from links on"
                " every startup. Disabled by default: this executes remote"
                " code on each boot without any owner action. Modules are"
                " always loaded from their local copies",
                validator=loader.validators.Boolean(),
            ),
            loader.ConfigValue(
                "share_link",
                doc=lambda: self.strings["share_link_doc"],
                validator=loader.validators.Boolean(),
            ),
            loader.ConfigValue(
                "basic_auth",
                None,
                lambda: self.strings["basic_auth_doc"],
                validator=loader.validators.Hidden(
                    loader.validators.RegExp(r"^.*:.*$")
                ),
            ),
            loader.ConfigValue(
                "command_emoji",
                "<tg-emoji emoji-id=5197195523794157505>▫️</tg-emoji>",
                lambda: "Emoji for command",
            ),
            loader.ConfigValue(
                "rich_mode",
                False,
                lambda: self.strings["rich_mode_doc"],
                validator=loader.validators.Boolean(),
            ),
            loader.ConfigValue(
                "show_banner",
                True,
                lambda: self.strings["show_banner_doc"],
                validator=loader.validators.Boolean(),
            ),
        )

    async def client_ready(self):
        if self.config["MODULES_REPO"].rstrip("/") == LEGACY_MODULES_REPO:
            self.config["MODULES_REPO"] = DEFAULT_MODULES_REPO

        settings = self.lookup("settings")
        if not settings and not getattr(self, "_skip_update_modules", False):
            deadline = time.monotonic() + 5.0
            while not (settings := self.lookup("settings")):
                if time.monotonic() >= deadline:
                    logger.warning(
                        "Settings module unavailable during LoaderMod.client_ready"
                    )
                    break
                await asyncio.sleep(0.1)

        self._storage = RemoteStorage(self._client)

        if settings:
            self.allmodules.add_aliases(settings.get("aliases", {}))
        else:
            self.allmodules.add_aliases(
                self._db.get("CoreMod", "aliases", {}) or {}
            )

        main.heroku.ready.set()

        asyncio.ensure_future(self._update_modules())

    @loader.loop(interval=3, wait_before=True, autostart=True)
    async def _config_autosaver(self):
        saved_any = False
        for mod in self.allmodules.modules + self.allmodules.libraries:
            if loader.save_module_config(mod):
                saved_any = True

        # PointerDict.update marks changed cells. Still sync direct nested edits
        # every ~60s, even when config values change on every tick.
        self._autosave_ticks = getattr(self, "_autosave_ticks", 0) + 1
        if self._autosave_ticks >= 20:
            self._autosave_ticks = 0
            self._db.save()
        elif saved_any:
            try:
                self._db.save(_incremental=True)
            except TypeError as exc:
                msg = str(exc)
                if (
                    "unexpected keyword argument '_incremental'" not in msg
                    and not (
                        exc.__traceback__ is not None
                        and exc.__traceback__.tb_next is None
                        and (
                            "_incremental" in msg
                            or "takes no keyword arguments" in msg
                        )
                    )
                ):
                    raise
                self._db.save()

    def update_modules_in_db(self):
        if self.allmodules.secure_boot:
            return

        raw_existing = self.get("loaded_modules", {})
        existing = dict(raw_existing) if isinstance(raw_existing, dict) else {}

        active_url_owners: dict[str, str] = {}
        for module in self.allmodules.modules:
            if (
                getattr(module, "_unloading", False) is True
                or not getattr(module, "_ratko_ready", True)
                or getattr(module, "_ratko_suspended", False) is True
            ):
                continue
            cls_name = module.__class__.__name__
            raw_origin = getattr(module, "__origin__", None)
            origin = raw_origin.strip() if isinstance(raw_origin, str) else ""
            lower_origin = origin.lower()
            if lower_origin.startswith(("http://", "https://")):
                active_url_owners[cls_name] = origin
                existing[cls_name] = origin
            elif origin and not lower_origin.startswith("<core"):
                existing.pop(cls_name, None)

        if active_url_owners:
            owned_urls = set(active_url_owners.values())
            for old_key, old_url in list(existing.items()):
                if (
                    isinstance(old_url, str)
                    and old_url.strip() in owned_urls
                    and active_url_owners.get(old_key) != old_url.strip()
                ):
                    existing.pop(old_key, None)

        self.set("loaded_modules", existing)

    def _get_banner_url(self, doc: str) -> str | None:
        match = re.search(r"# ?meta banner: ?(.+)", doc)
        return match.group(1).strip() if match else None

    def _repo_to_label(self, repo: str) -> str:
        parsed = urlparse(repo)
        parts = [p for p in parsed.path.strip("/").split("/") if p]
        if len(parts) >= 2:
            return f"{parts[0]}/{parts[1]}"
        return repo

    @loader.command(alias="dlm")
    async def dlmod(self, message: Message, force_pm: bool = False):
        if args := utils.get_args(message):
            match args:
                case [single]:
                    args = single
                    await utils.answer(message, self.strings["finding_module_in_repos"])
                    if (
                        await self.download_and_install(args, message, force_pm)
                        == MODULE_LOADING_FORBIDDEN
                    ):
                        return

                    self.update_modules_in_db()
                case _:
                    not_installed = []
                    loaded_modules = []

                    message = await utils.answer(
                        message, f"Installing {len(args)} modules..."
                    )

                    for arg in args:
                        result = await self.download_and_install(
                            arg, _loaded_modules=loaded_modules
                        )
                        if result != MODULE_LOADING_SUCCESS:
                            not_installed.append(arg)

                    self.update_modules_in_db()

                    rich_mode = (
                        self.config["rich_mode"] and self._rich_messages_supported()
                    )
                    result_message = self._batch_loaded_message(
                        loaded_modules, not_installed, rich=rich_mode
                    )
                    if not rich_mode:
                        await utils.answer(
                            message, result_message, parse_mode="HTML"
                        )
                    elif self._client.heroku_me.premium:
                        await utils.answer(message, rich_message=result_message)
                    else:
                        await self.inline.form(
                            text=f"{len(loaded_modules)} Modules loaded",
                            message=message,
                            rich_message=result_message,
                            silent=True,
                            ttl=600,
                        )
        else:
            await self.inline.list(
                message,
                [
                    self.strings["avail_header"]
                    + f"\n☁️ {repo.strip('/')}\n\n"
                    + "\n".join(
                        [
                            " | ".join(chunk)
                            for chunk in utils.chunks(
                                [
                                    f"<code>{i}</code>"
                                    for i in sorted(
                                        [
                                            utils.escape_html(
                                                i.split("/")[-1].split(".")[0]
                                            )
                                            for i in mods.values()
                                        ]
                                    )
                                ],
                                5,
                            )
                        ]
                    )
                    for repo, mods in (await self.get_repo_list()).items()
                ],
            )

    @loader.command()
    async def dlmall(self, message: Message):
        repos = [self.config["MODULES_REPO"]] + self.config["ADDITIONAL_REPOS"]
        repos = [r for r in repos if r.startswith("http")]
        buttons = [
            [
                {
                    "text": self._repo_to_label(repo),
                    "callback": self._inline__install_all_from_repo,
                    "args": (repo,),
                }
            ]
            for repo in repos
        ]
        await self.inline.form(
            self.strings["choose_repo"],
            message,
            reply_markup=buttons,
        )

    async def _inline__install_all_from_repo(
        self,
        call: InlineCall,
        repo: str,
    ):
        await call.edit(self.strings["installing_all_from_repo"])

        links = await self._get_repo(repo)

        if not links:
            await call.edit(self.strings["dlm_all_from_repo_error_nomods"])
            return

        not_installed = []

        for link in links:
            full_url = f"{repo.strip('/')}/{link}.py"
            result = await self.download_and_install(full_url)
            if result != MODULE_LOADING_SUCCESS:
                not_installed.append(link.split("/")[-1])

        installed_count = len(links) - len(not_installed)

        if installed_count == 0:
            await call.edit(self.strings["dlm_all_from_repo_error_nomods"])
        elif not_installed:
            failed_list = "\n".join(not_installed)
            await call.edit(
                self.strings["dlm_all_from_repo_error_somemods"]
                + "<blockquote expandable>"
                + failed_list
                + "</blockquote>"
            )
        else:
            await call.edit(self.strings["installed_all_from_repo"])

        self.update_modules_in_db()

    async def _get_modules_to_load(self):
        todo = self.get("loaded_modules", {})
        logger.debug("Loading modules: %s", todo)
        return todo

    async def _get_repo(self, repo: str) -> list[str]:
        repo = repo.strip("/")

        if repo == DEFAULT_MODULES_REPO:
            return []

        if self._links_cache.get(repo, {}).get("exp", 0) >= time.time():
            return self._links_cache[repo]["data"]

        try:
            content = await utils.run_sync(
                fetch_text,
                f"{repo}/full.txt",
                auth=self.config["basic_auth"],
                trusted_url=self.config["MODULES_REPO"],
            )
        except Exception:
            logger.debug(
                "Can't load repo %s contents",
                repo,
                exc_info=True,
            )
            return []

        self._links_cache[repo] = {
            "exp": time.time() + 5 * 60,
            "data": [
                link.strip()
                for link in content.splitlines()
                if link.strip() and not link.lstrip().startswith("#")
            ],
        }

        return self._links_cache[repo]["data"]

    async def get_repo_list(
        self,
        only_primary: bool = False,
    ) -> dict:
        return {
            repo: {
                f"Mod/{repo_id}/{i}": f'{repo.strip("/")}/{link}.py'
                for i, link in enumerate(set(await self._get_repo(repo)))
            }
            for repo_id, repo in enumerate(
                [self.config["MODULES_REPO"]]
                + ([] if only_primary else self.config["ADDITIONAL_REPOS"])
            )
            if repo.startswith("http")
        }

    async def get_links_list(self) -> list[str]:
        links = await self.get_repo_list()
        main_repo = list(links.pop(self.config["MODULES_REPO"]).values())
        return main_repo + list(dict(ChainMap(*list(links.values()))).values())

    async def _find_link(self, module_name: str) -> str | bool:
        return next(
            filter(
                lambda link: link.lower().endswith(f"/{module_name.lower()}.py"),
                await self.get_links_list(),
            ),
            False,
        )

    def _batch_loaded_message(
        self, modules: list, failed: list[str], *, rich: bool = True
    ) -> str:
        """Render batch results as Rich details or regular HTML blockquotes."""
        header = (
            '<tg-emoji emoji-id="5872771279337033184">⬇️</tg-emoji> '
            f"<b>{len(modules)} Modules loaded</b>"
        )
        parts = [f"<p>{header}</p>" if rich else header]
        prefix = utils.escape_html(self.get_prefix())
        emoji = self.config["command_emoji"]

        def section(title: str, lines: list[str], suffix: str = ""):
            if rich:
                parts.append(
                    f"<details><summary>{title}{suffix}</summary>"
                    + "".join(f"<p>{line}</p>" for line in lines)
                    + "</details>"
                )
            else:
                parts.append(f"\n\n<b>{title}</b>{suffix}")
                if lines:
                    parts.append(
                        "\n<blockquote expandable>"
                        + "\n".join(lines)
                        + "</blockquote>"
                    )

        for module in modules:
            strings = getattr(module, "strings", {})
            try:
                name = strings["name"]
            except (KeyError, TypeError, AttributeError):
                name = None
            if not name or name == "Unknown strings: name":
                base_strings = getattr(strings, "_base_strings", {})
                name = base_strings.get("name")
            if not name:
                class_strings = getattr(type(module), "strings", {})
                name = (
                    class_strings.get("name")
                    if isinstance(class_strings, dict)
                    else None
                )
            name = name or "Unnamed module"

            version = getattr(module, "__version__", None)
            if isinstance(version, (tuple, list)):
                version = ".".join(map(str, version))
            elif version is not None:
                version = str(version).strip()
            version_suffix = (
                f" <code>({utils.escape_html(version)})</code>" if version else ""
            )
            lines = []
            for command, handler in getattr(module, "commands", {}).items():
                description = inspect.getdoc(handler) or self.strings["undoc"]
                description = utils.escape_html(description)
                if rich:
                    description = description.replace("\n", "<br/>")
                lines.append(
                    f"{emoji} <code>{prefix}{utils.escape_html(command)}</code>"
                    f" - {description}"
                )
            section(
                '<tg-emoji emoji-id="4916086774649848789">🔗</tg-emoji> '
                + utils.escape_html(str(name)),
                lines,
                version_suffix,
            )
        if failed:
            section(
                "Not loaded",
                [f"<code>{utils.escape_html(name)}</code>" for name in failed],
            )
        return "".join(parts)

    def _rich_messages_supported(self) -> bool:
        """Check whether Rich messages can actually be delivered here"""
        if not hasattr(self._client, "send_rich_message"):
            return False

        return all(
            "rich_message" in inspect.signature(func).parameters
            for func in (utils.answer, self.inline.form)
        )

    @staticmethod
    def _normalize_source_for_hash(source: str) -> bytes:
        return (
            source.lstrip("\ufeff")
            .replace("\r\n", "\n")
            .replace("\r", "\n")
            .encode("utf-8")
        )

    async def download_and_install(
        self,
        module_name: str,
        message: Message | None = None,
        force_pm: bool = False,
        name: str | None = None,
        _loaded_modules: list | None = None,
        boot_update: bool = False,
    ) -> int:
        try:
            blob_link = False
            module_name = module_name.strip()
            if urlparse(module_name).netloc:
                url = module_name
                resolved_name = name
                if re.match(
                    r"^(https:\/\/github\.com\/.*?\/.*?\/blob\/.*\.py)|"
                    r"(https:\/\/gitlab\.com\/.*?\/.*?\/-\/blob\/.*\.py)$",
                    url,
                ):
                    url = url.replace("/blob/", "/raw/")
                    blob_link = True
            else:
                url = await self._find_link(module_name)
                resolved_name = name or module_name

                if not url:
                    logger.warning(
                        "Module %s was not found in configured repos", module_name
                    )
                    if message is not None:
                        await utils.answer(message, self.strings["no_module"])

                    return MODULE_LOADING_FAILED

            if message:
                message = await utils.answer(
                    message,
                    self.strings["installing"].format(module_name),
                )

            try:
                r = await self._storage.fetch(
                    url,
                    auth=self.config["basic_auth"],
                    trusted_url=self.config["MODULES_REPO"],
                )
            except Exception as e:
                requests_mod = sys.modules.get("requests")
                http_error_cls = (
                    getattr(
                        getattr(requests_mod, "exceptions", None),
                        "HTTPError",
                        None,
                    )
                    if requests_mod is not None
                    else None
                )
                logger.warning(
                    "Failed to download module %s from %s: %s",
                    module_name,
                    url,
                    e,
                )
                if message is not None:
                    if http_error_cls is not None and isinstance(e, http_error_cls):
                        await utils.answer(message, self.strings["no_module"])
                    else:
                        err_text = str(e).strip()
                        await utils.answer(
                            message,
                            (
                                f"{self.strings['load_failed']}\n"
                                f"<code>{utils.escape_html(err_text)}</code>"
                            )
                            if err_text
                            else self.strings["load_failed"],
                        )

                return MODULE_LOADING_FAILED

            if boot_update and resolved_name:
                getter = getattr(self, "get", None)
                current_loaded = (
                    getter("loaded_modules", None)
                    if callable(getter) and getattr(self, "_db", None) is not None
                    else None
                )
                if isinstance(current_loaded, dict):
                    db_url = current_loaded.get(resolved_name)
                    if not isinstance(db_url, str) or db_url.strip() not in {
                        module_name,
                        url,
                    }:
                        logger.debug(
                            "Skipping boot reload of %s: DB entry changed during fetch",
                            resolved_name,
                        )
                        return MODULE_LOADING_SUCCESS

            if boot_update and isinstance(r, str):
                remote_hash = hashlib.sha256(
                    self._normalize_source_for_hash(r)
                ).hexdigest()
                for mod in getattr(self.allmodules, "modules", ()):
                    cls_name = mod.__class__.__name__
                    raw_origin = getattr(mod, "__origin__", None)
                    mod_origin = (
                        raw_origin.strip() if isinstance(raw_origin, str) else ""
                    )
                    if (resolved_name and cls_name == resolved_name) or (
                        mod_origin and mod_origin == url
                    ):
                        local_source = getattr(mod, "__source__", None)
                        if (
                            isinstance(local_source, str)
                            and hashlib.sha256(
                                self._normalize_source_for_hash(local_source)
                            ).hexdigest()
                            == remote_hash
                        ):
                            logger.debug(
                                "Skipping boot reload of unchanged module %s (%s)",
                                cls_name,
                                url,
                            )
                            return MODULE_LOADING_SUCCESS

            installed = await self.load_module(
                r,
                message,
                resolved_name,
                url,
                blob_link=blob_link,
                _raise_install_errors=True,
                _loaded_modules=_loaded_modules,
                boot_update=boot_update,
            )

            if not installed:
                if boot_update and resolved_name:
                    getter = getattr(self, "get", None)
                    current_loaded = (
                        getter("loaded_modules", None)
                        if callable(getter) and getattr(self, "_db", None) is not None
                        else None
                    )
                    if isinstance(current_loaded, dict):
                        db_url = current_loaded.get(resolved_name)
                        if not isinstance(db_url, str) or db_url.strip() not in {
                            module_name,
                            url,
                        }:
                            logger.debug(
                                "Skipping boot reload of %s: DB entry changed during installation",
                                resolved_name,
                            )
                            return MODULE_LOADING_SUCCESS
                raise ModuleInstallError(f"Module {module_name} was not installed")

            return MODULE_LOADING_SUCCESS
        except Exception:
            logger.exception("Failed to install external module %s", module_name)
            return MODULE_LOADING_FAILED

    @loader.command(alias="lm")
    async def loadmod(self, message: Message):
        msg = message if message.file else (await message.get_reply_message())

        if msg is None or msg.media is None:
            await utils.answer(message, self.strings["provide_module"])
            return

        await utils.answer(message, self.strings["loading_module_via_file"])

        doc = await msg.download_media(bytes)

        try:
            doc = doc.decode()
        except UnicodeDecodeError:
            await utils.answer(message, self.strings["bad_unicode"])
            return

        await self.load_module(doc, message, save_fs=True)

    async def approve_internal(
        self,
        call: InlineCall,
        channel: "hints.EntityLike",  # type: ignore  # noqa
        event: asyncio.Event,
    ):
        """
        Don't you dare call it externally
        """
        await self._client(JoinChannelRequest(channel))
        event.status = True
        event.set()

        await call.edit(
            (
                "💫 <b>Joined <a"
                f' href="https://t.me/{channel.username}">{utils.escape_html(channel.title)}</a></b>'
            ),
            photo="https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg",
        )

    @staticmethod
    def _is_requirement_installed(requirement: str) -> bool:
        if not isinstance(requirement, str) or not requirement:
            return False
        if re.search(r"[<>=!~;@\[\s:/]", requirement):
            return False
        try:
            importlib.metadata.distribution(requirement)
            return True
        except (importlib.metadata.PackageNotFoundError, ValueError):
            return False

    async def install_requirements(
        self, requirements: list, *, force: bool = False
    ) -> bool:
        if not requirements:
            return True

        if force:
            to_install = list(requirements)
        else:
            to_install = [
                req
                for req in requirements
                if not self._is_requirement_installed(req)
            ]
            if not to_install:
                logger.debug("Requirements already satisfied: %s", requirements)
                return True

        is_venv = hasattr(sys, "real_prefix") or sys.prefix != getattr(
            sys, "base_prefix", sys.prefix
        )
        need_user_flag = loader.USER_INSTALL and not is_venv

        cmd = [
            sys.executable,
            "-m",
            "pip",
            "install",
            "--upgrade",
            "-q",
            "--disable-pip-version-check",
            "--no-warn-script-location",
            *(["--user"] if need_user_flag else []),
            *to_install,
        ]

        utils.ensure_child_watcher()
        try:
            pip = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )

            out, err = await pip.communicate()
        except Exception:
            logger.exception("Pip requirements install failed to start: %s", cmd)
            return False

        if pip.returncode != 0:
            logger.error(
                "Pip requirements install failed (%s) with exit code %s: %s",
                " ".join(cmd),
                pip.returncode,
                (err or out).decode(errors="ignore").strip() or "<no output>",
            )
            return False

        return True

    async def install_packages(self, packages: list):
        try:
            is_root = os.geteuid() == 0

            def _which(names):
                for n in names:
                    p = shutil.which(n)
                    if p:
                        return p
                return None

            pm = None
            if _which(["apt", "apt-get"]):
                pm = "apt"
            elif _which(["apk"]):
                pm = "apk"
            elif _which(["dnf"]):
                pm = "dnf"
            elif _which(["yum"]):
                pm = "yum"
            elif _which(["pacman"]):
                pm = "pacman"
            elif _which(["brew"]):
                pm = "brew"

            if not pm:
                logger.error(
                    "Can't install system packages %s: no supported package manager found",
                    packages,
                )
                return False

            cmd = []
            if pm == "apt":
                tool = _which(["apt", "apt-get"])
                cmd = [tool, "install", "-y", *packages]
            elif pm == "apk":
                cmd = ["apk", "add", "--no-cache", *packages]
            elif pm == "dnf":
                cmd = ["dnf", "install", "-y", *packages]
            elif pm == "yum":
                cmd = ["yum", "install", "-y", *packages]
            elif pm == "pacman":
                cmd = ["pacman", "-Syu", "--noconfirm", *packages]
            elif pm == "brew":
                cmd = ["brew", "install", *packages]

            if not is_root and shutil.which("sudo"):
                cmd = ["sudo", *cmd]

            utils.ensure_child_watcher()
            proc = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )

            out, err = await proc.communicate()

            if proc.returncode != 0:
                logger.error(
                    "System package install failed (%s) with exit code %s: %s",
                    " ".join(cmd),
                    proc.returncode,
                    err.decode(errors="ignore") if err else out.decode(errors="ignore"),
                )
                return False

            return True
        except Exception:
            logger.exception("install_packages failed")
            return False

    @staticmethod
    def _get_module_uid(doc: str) -> str:
        """Recognize both Module and loader.Module; keep fallback names stable."""
        try:
            tree = ast.parse(doc)
            names = {"Module"}
            for node in tree.body:
                if isinstance(node, ast.ImportFrom):
                    names.update(
                        alias.asname or alias.name
                        for alias in node.names
                        if alias.name == "Module"
                    )
            for node in tree.body:
                if isinstance(node, ast.ClassDef) and any(
                    isinstance(base, ast.Name) and base.id in names
                    or isinstance(base, ast.Attribute) and base.attr == "Module"
                    for base in node.bases
                ):
                    return node.name
        except SyntaxError:
            pass
        return "__extmod_" + hashlib.sha256(doc.encode("utf-8")).hexdigest()[:24]

    async def load_module(
        self,
        doc: str,
        message: Message,
        name: str | None = None,
        origin: str = "<string>",
        did_requirements: bool = False,
        save_fs: bool = True,
        blob_link: bool = False,
        did_requires: bool = False,
        did_packages: bool = False,
        _raise_install_errors: bool = False,
        _loaded_modules: list | None = None,
        boot_update: bool = False,
        _attempted_requirements: set[str] | None = None,
        _requires_can_force_retry: bool = False,
    ) -> bool:
        module_label = name or origin
        is_blob_link = bool(blob_link)

        def _boot_update_still_in_db() -> bool:
            if not boot_update:
                return True
            getter = getattr(self, "get", None)
            if not callable(getter) or getattr(self, "_db", None) is None:
                return True
            current_loaded = getter("loaded_modules", None)
            if not isinstance(current_loaded, dict):
                return True
            expected_urls = (
                {origin.strip()}
                if isinstance(origin, str) and origin.strip()
                else set()
            )
            if is_blob_link and isinstance(origin, str) and origin.strip():
                expected_urls.add(origin.strip().replace("/raw/", "/blob/"))
            if name:
                db_url = current_loaded.get(name)
                return isinstance(db_url, str) and (
                    not expected_urls or db_url.strip() in expected_urls
                )
            if expected_urls:
                return any(
                    isinstance(val, str) and val.strip() in expected_urls
                    for val in current_loaded.values()
                )
            return True

        if (
            any(line.replace(" ", "") == "#scope:ffmpeg" for line in doc.splitlines())
            and shutil.which("ffmpeg") is None
        ):
            logger.error(
                "Module %s requires ffmpeg, but ffmpeg is not installed",
                module_label,
            )
            if isinstance(message, Message):
                await utils.answer(message, self.strings["ffmpeg_required"])
            return False

        if (
            any(line.replace(" ", "") == "#scope:inline" for line in doc.splitlines())
            and not self.inline.init_complete
        ):
            logger.error(
                "Module %s requires inline mode, but inline initialization failed",
                module_label,
            )
            if isinstance(message, Message):
                await utils.answer(message, self.strings["inline_init_failed"])
            return False

        if ver_match := re.search(
            r"# ?scope: ?heroku_min[ \t]+(\d+(?:\.\d+)+)", doc
        ):
            ver = ver_match.group(1)
            ver_ = tuple(map(int, ver.split(".")))
            if main.__version__ < ver_:
                logger.error(
                    "Module %s requires Ratko %s, current version is %s",
                    module_label,
                    ver,
                    ".".join(map(str, main.__version__)),
                )
                if isinstance(message, Message):
                    if getattr(message, "file", None):
                        m = utils.get_chat_id(message)
                        await message.edit("")
                    else:
                        m = message

                    await self.inline.form(
                        self.strings["version_incompatible"].format(ver),
                        m,
                        reply_markup=[
                            {
                                "text": self.lookup("updater").strings("btn_update"),
                                "callback": self.lookup("updater").inline_update,
                            },
                            {
                                "text": self.lookup("updater").strings("cancel"),
                                "action": "close",
                            },
                        ],
                    )
                return False

        developer = re.search(r"# ?meta developer: ?(.+)", doc)
        developer = developer.group(1) if developer else False

        if not did_requires:
            requirements = loader.parse_pip_requirements(doc)
            if requirements:
                result = await self.install_requirements(requirements)
                if not result:
                    logger.error(
                        "Module %s requirements from #scope:requires failed to install: %s",
                        module_label,
                        requirements,
                    )
                    if message is not None:
                        await utils.answer(message, self.strings["requirements_failed"])

                    return False

                importlib.invalidate_caches()

                if not _boot_update_still_in_db():
                    logger.debug(
                        "Skipping boot reload of %s: DB entry removed during pip install",
                        module_label,
                    )
                    return False

                kwargs = utils.get_kwargs()
                kwargs["did_requires"] = True
                kwargs["_requires_can_force_retry"] = True

                return await self.load_module(**kwargs)  # Try again

        if not did_packages:
            packages = []
            try:
                packages = list(
                    filter(
                        lambda x: not x.startswith(("-", "_", ".")),
                        map(
                            str.strip,
                            loader.VALID_APT_PACKAGES.search(doc)[1].split(),
                        ),
                    )
                )
            except TypeError:
                pass

            if packages:
                result = await self.install_packages(packages)

                if not result:
                    logger.error(
                        "Module %s system packages from #scope:packages failed to install: %s",
                        module_label,
                        packages,
                    )
                    if message is not None:
                        await utils.answer(message, self.strings["requirements_failed"])
                    return False

                importlib.invalidate_caches()

                if not _boot_update_still_in_db():
                    logger.debug(
                        "Skipping boot reload of %s: DB entry removed during package install",
                        module_label,
                    )
                    return False

                kwargs = utils.get_kwargs()
                kwargs["did_packages"] = True

                return await self.load_module(**kwargs)

        if not _boot_update_still_in_db():
            logger.debug(
                "Skipping boot reload of %s: DB entry removed before registration",
                module_label,
            )
            return False

        blob_link = self.strings["blob_link"] if blob_link else ""

        class_uid = self._get_module_uid(doc)
        tg_id = getattr(getattr(self, "_client", None), "tg_id", None)
        if tg_id is None:
            tg_id = getattr(
                getattr(getattr(self, "allmodules", None), "client", None),
                "tg_id",
                None,
            )
        if (isinstance(tg_id, int) and not isinstance(tg_id, bool)) or (
            isinstance(tg_id, str) and tg_id
        ):
            suffix = f"_{tg_id}"
            uid = class_uid if class_uid.endswith(suffix) else f"{class_uid}{suffix}"
        else:
            uid = class_uid

        module_name = f"heroku.modules.{uid}"

        async def restart_inline(call: InlineCall):
            await call.edit(self.strings["requirements_restarted"])
            await self.invoke("restart", "-f", message=message)

        instance = None

        async def core_overwrite(e: CoreOverwriteError):
            nonlocal message

            if instance is not None:
                with contextlib.suppress(Exception):
                    await self.allmodules._shutdown_module(
                        instance, "failed installation"
                    )
                with contextlib.suppress(Exception):
                    self.allmodules.modules.remove(instance)

            if not message:
                return

            await utils.answer(
                message,
                self.strings[f"overwrite_{e.type}"].format(
                    *(
                        (e.target,)
                        if e.type == "module"
                        else (utils.escape_html(self.get_prefix()), e.target)
                    )
                ),
            )

        try:
            try:
                spec = ModuleSpec(
                    module_name,
                    loader.StringLoader(doc, f"<external {module_name}>"),
                    origin=f"<external {module_name}>",
                )
                instance = await self.allmodules.register_module(
                    spec,
                    module_name,
                    origin,
                    save_fs=False,
                    install_requires=False,
                )
            except ImportError as e:
                exc_name = getattr(e, "name", None) or ""
                top_pkg = exc_name.split(".", 1)[0]
                declared_requirements = []
                if (
                    (not did_requires or _requires_can_force_retry)
                    and top_pkg.lower()
                    not in getattr(loader, "INTERNAL_IMPORT_PACKAGES", ())
                ):
                    declared_requirements = loader.parse_pip_requirements(doc)

                next_attempted: set[str] | None = None
                retry_declared = False
                if declared_requirements:
                    requirements = declared_requirements
                    retry_declared = True
                    exc_label = exc_name or requirements[0]
                else:
                    req_name = loader.resolve_missing_requirement(e)
                    if not req_name:
                        raise

                    attempted = (
                        set(_attempted_requirements)
                        if _attempted_requirements
                        else set()
                    )
                    req_key = req_name.lower()
                    if did_requirements or req_key in attempted or len(attempted) >= 5:
                        logger.error(
                            "Module %s still requires missing dependency %s after installation",
                            module_label,
                            e.name,
                        )
                        if message is not None:
                            await self.inline.form(
                                message=message,
                                text=self.strings["requirements_restart"].format(
                                    e.name
                                ),
                                reply_markup=[
                                    {"text": "🚀 Restart", "callback": restart_inline}
                                ],
                            )

                        return False

                    attempted.add(req_key)
                    next_attempted = attempted
                    requirements = [req_name]
                    exc_label = exc_name or req_name

                logger.info(
                    "Module loading failed, attemping dependency installation (%s)",
                    exc_label,
                )
                logger.debug("Installing requirements: %s", requirements)

                if message is not None:
                    await utils.answer(
                        message,
                        self.strings["requirements_installing"].format(
                            "\n".join(
                                f"{self.config['command_emoji']}" f" {req}"
                                for req in requirements
                            )
                        ),
                    )

                install_reqs = self.install_requirements
                result = await (
                    install_reqs(requirements, force=True)
                    if loader._callable_accepts_kwarg(install_reqs, "force")
                    else install_reqs(requirements)
                )
                if not result:
                    logger.error(
                        "Module %s dependency installation failed: %s",
                        module_label,
                        requirements,
                    )
                    if message is not None:
                        await utils.answer(message, self.strings["requirements_failed"])

                    return False

                importlib.invalidate_caches()

                if not _boot_update_still_in_db():
                    logger.debug(
                        "Skipping boot reload of %s: DB entry removed during dependency retry",
                        module_label,
                    )
                    return False

                kwargs = utils.get_kwargs()
                if retry_declared:
                    kwargs["did_requires"] = True
                    kwargs["_requires_can_force_retry"] = False
                if next_attempted is not None:
                    kwargs["_attempted_requirements"] = next_attempted
                    if len(next_attempted) >= 5:
                        kwargs["did_requirements"] = True

                return await self.load_module(**kwargs)  # Try again
            except CoreOverwriteError as e:
                logger.error(
                    "Module %s tried to overwrite core %s %s",
                    module_label,
                    e.type,
                    e.target,
                )
                await core_overwrite(e)
                return False
            except (loader.LoadError, ScamDetectionError) as e:
                logger.error("Module %s failed security checks: %s", module_label, e)
                if instance is not None:
                    if instance in self.allmodules.modules:
                        self.allmodules.modules.remove(instance)
                    with contextlib.suppress(Exception):
                        await self.allmodules._shutdown_module(
                            instance, "failed installation"
                        )

                if message:
                    if isinstance(e, loader.LoadError):
                        await utils.answer(
                            message,
                            (
                                "<tg-emoji emoji-id=5287372146039861774>❌</tg-emoji>"
                                f" <b>{utils.escape_html(str(e))}</b>"
                            ),
                        )
                    elif isinstance(e, ScamDetectionError):
                        await utils.answer(
                            message,
                            (
                                self.strings["scam_module"].format(
                                    name=(
                                        instance.__class__.__name__
                                        if instance is not None
                                        else module_label
                                    ),
                                    prefix=self.get_prefix(),
                                )
                            ),
                        )
                return False
        except Exception as e:
            logger.exception("Loading external module failed due to %s", e)

            if message is not None:
                await utils.answer(message, self.strings["load_failed"])

            return False

        if hasattr(instance, "__version__") and isinstance(instance.__version__, tuple):
            version = (
                "<b><i>"
                f" (v{'.'.join(list(map(str, list(instance.__version__))))})</i></b>"
            )
        else:
            version = ""

        try:
            try:
                self.allmodules.send_config_one(instance)

                async def inner_proxy():
                    nonlocal instance, message
                    while True:
                        if hasattr(instance, "heroku_wait_channel_approve"):
                            if message:
                                (
                                    module,
                                    channel,
                                    reason,
                                ) = instance.heroku_wait_channel_approve
                                message = await utils.answer(
                                    message,
                                    self.strings["wait_channel_approve"].format(
                                        module,
                                        channel.username,
                                        utils.escape_html(channel.title),
                                        utils.escape_html(reason),
                                        self.inline.bot_username,
                                    ),
                                )
                                return

                        await asyncio.sleep(0.1)

                task = asyncio.ensure_future(inner_proxy())
                try:
                    await self.allmodules.send_ready_one(
                        instance,
                        no_self_unload=True,
                        from_dlmod=bool(message),
                    )
                finally:
                    task.cancel()
                    await asyncio.gather(task, return_exceptions=True)

                if (
                    getattr(instance, "_unloading", False) is True
                    or instance not in self.allmodules.modules
                ):
                    logger.info(
                        "Module %s was unloaded during initialization; aborting installation",
                        module_label,
                    )
                    return False

                if save_fs:
                    self.allmodules.save_module_fs(instance)
            except CoreOverwriteError as e:
                logger.error(
                    "Module %s tried to overwrite core %s %s during ready stage",
                    module_label,
                    e.type,
                    e.target,
                )
                await core_overwrite(e)
                return False
            except (loader.LoadError, ScamDetectionError) as e:
                logger.error(
                    "Module %s failed during ready security checks: %s",
                    module_label,
                    e,
                )
                if instance in self.allmodules.modules:
                    self.allmodules.modules.remove(instance)
                with contextlib.suppress(Exception):
                    await self.allmodules._shutdown_module(
                        instance, "failed installation"
                    )

                if message:
                    if isinstance(e, loader.LoadError):
                        await utils.answer(
                            message,
                            (
                                "<tg-emoji emoji-id=5287372146039861774>❌</tg-emoji>"
                                f" <b>{utils.escape_html(str(e))}</b>"
                            ),
                        )
                    elif isinstance(e, ScamDetectionError):
                        await utils.answer(
                            message,
                            (
                                self.strings["scam_module"].format(
                                    name=instance.__class__.__name__,
                                    prefix=self.get_prefix(),
                                )
                            ),
                        )
                return False
            except loader.SelfUnload as e:
                logger.warning(
                    "Module %s unloaded itself during installation: %s",
                    module_label,
                    e,
                )
                if instance in self.allmodules.modules:
                    self.allmodules.modules.remove(instance)
                with contextlib.suppress(Exception):
                    await self.allmodules._shutdown_module(
                        instance, "failed installation"
                    )

                if message:
                    await utils.answer(
                        message,
                        (
                            "<tg-emoji emoji-id=5287372146039861774>❌</tg-emoji>"
                            f" <b>{utils.escape_html(str(e))}</b>"
                        ),
                    )
                return False
            except loader.SelfSuspend as e:
                logger.warning(
                    "Module %s suspended itself during installation: %s",
                    module_label,
                    e,
                )
                if message:
                    await utils.answer(
                        message,
                        (
                            "🥶 <b>Module suspended itself\nReason:"
                            f" {utils.escape_html(str(e))}</b>"
                        ),
                    )
                return False
        except asyncio.CancelledError:
            if instance in self.allmodules.modules:
                self.allmodules.modules.remove(instance)
            await self.allmodules._shutdown_module(instance, "cancelled installation")
            raise
        except Exception as e:
            if instance in self.allmodules.modules:
                self.allmodules.modules.remove(instance)
            await self.allmodules._shutdown_module(instance, "failed installation")
            logger.exception("Module threw because of %s", e)

            if message is not None:
                await utils.answer(message, self.strings["load_failed"])

            return False

        effective_origin = getattr(instance, "__origin__", None)
        effective_origin = (
            effective_origin.strip() if isinstance(effective_origin, str) else ""
        )
        if (
            effective_origin.lower().startswith(("http://", "https://"))
            and getattr(self, "_db", None) is not None
            and callable(getattr(self, "get", None))
            and callable(getattr(self, "set", None))
        ):
            new_name = instance.__class__.__name__
            raw_loaded = self.get("loaded_modules", {})
            if isinstance(raw_loaded, dict):
                stale_names = [
                    old_name
                    for old_name, old_url in raw_loaded.items()
                    if isinstance(old_name, str)
                    and old_name != new_name
                    and isinstance(old_url, str)
                    and old_url.strip() == effective_origin
                ]
                if stale_names:
                    updated_loaded = dict(raw_loaded)
                    tg_id = getattr(getattr(self, "_client", None), "tg_id", None)
                    loaded_dir_resolved = (
                        Path(loader.LOADED_MODULES_DIR).resolve()
                        if save_fs and tg_id is not None
                        else None
                    )
                    new_path = (
                        os.path.join(
                            loader.LOADED_MODULES_DIR,
                            f"{new_name}_{tg_id}.py",
                        )
                        if save_fs and tg_id is not None
                        else None
                    )
                    for old_name in stale_names:
                        stale_mods = [
                            mod
                            for mod in list(getattr(self.allmodules, "modules", ()))
                            if mod is not instance and mod.__class__.__name__ == old_name
                        ]
                        skipped_core = False
                        for old_mod in stale_mods:
                            if (
                                str(getattr(old_mod, "__origin__", "") or "").startswith(
                                    "<core"
                                )
                                and not getattr(
                                    self.allmodules, "_remove_core_protection", False
                                )
                            ):
                                skipped_core = True
                                continue
                            save_cfg = getattr(loader, "save_module_config", None)
                            if callable(save_cfg):
                                try:
                                    save_cfg(old_mod)
                                except Exception:
                                    logger.exception(
                                        "Failed to save settings for renamed module %s",
                                        old_name,
                                    )
                            if old_mod in self.allmodules.modules:
                                self.allmodules.modules.remove(old_mod)
                            if hasattr(self.allmodules, "_lookup_cache"):
                                del self.allmodules._lookup_cache
                            try:
                                shutdown = getattr(
                                    self.allmodules, "_shutdown_module", None
                                )
                                if callable(shutdown):
                                    await shutdown(old_mod, "unload")
                                else:
                                    for method_name in (
                                        "unregister_raw_handlers",
                                        "unregister_bot_update_handlers",
                                        "unregister_commands",
                                        "unregister_watchers",
                                        "unregister_inline_stuff",
                                        "unregister_event_handlers",
                                    ):
                                        unreg = getattr(
                                            self.allmodules, method_name, None
                                        )
                                        if callable(unreg):
                                            unreg(old_mod, "unload")
                                    forget = getattr(
                                        self.allmodules,
                                        "_forget_module_namespace",
                                        None,
                                    )
                                    if callable(forget):
                                        forget(old_mod)
                            except Exception:
                                logger.warning(
                                    "Failed to unload renamed module %s (replaced by %s)",
                                    old_name,
                                    new_name,
                                    exc_info=True,
                                )
                        if not skipped_core and hasattr(
                            utils, "unregister_placeholders"
                        ):
                            utils.unregister_placeholders(old_name)
                        if save_fs and tg_id is not None and old_name.isidentifier():
                            stale_path = os.path.join(
                                loader.LOADED_MODULES_DIR,
                                f"{old_name}_{tg_id}.py",
                            )
                            if (
                                not os.path.islink(stale_path)
                                and os.path.isfile(stale_path)
                                and Path(stale_path).parent.resolve()
                                == loaded_dir_resolved
                            ):
                                is_same_file = False
                                if new_path is not None and os.path.exists(new_path):
                                    with contextlib.suppress(OSError):
                                        is_same_file = os.path.samefile(
                                            stale_path, new_path
                                        )
                                if not is_same_file:
                                    with contextlib.suppress(OSError):
                                        os.remove(stale_path)
                                        logger.debug(
                                            "Removed %s file at path %s",
                                            old_name,
                                            stale_path,
                                        )
                        if save_fs:
                            updated_loaded.pop(old_name, None)
                    if save_fs and not getattr(self.allmodules, "secure_boot", False):
                        updated_loaded[new_name] = effective_origin
                        self.set("loaded_modules", updated_loaded)

        if save_fs and not boot_update:
            update_db = getattr(self, "update_modules_in_db", None)
            if callable(update_db):
                update_db()

        instance.heroku_meta_pic = next(
            (
                line.replace(" ", "").split("#metapic:", maxsplit=1)[1]
                for line in doc.splitlines()
                if line.replace(" ", "").startswith("#metapic:")
            ),
            None,
        )

        settings = self.lookup("settings")
        stored_aliases = settings.get("aliases", {}) if settings else {}
        if isinstance(stored_aliases, dict) and stored_aliases:
            module_commands = {
                name.lower() for name in getattr(instance, "commands", {})
            }
            for alias, cmd in stored_aliases.items():
                if not isinstance(cmd, str):
                    continue
                _cmd = cmd.split(maxsplit=1)
                if _cmd and _cmd[0].lower() in module_commands:
                    self.allmodules.add_alias(alias, *_cmd)

        try:
            modname = instance.strings("name")
        except (KeyError, AttributeError):
            modname = getattr(instance, "name", instance.__class__.__name__)

        if _loaded_modules is not None:
            _loaded_modules.append(instance)

        if message is None:
            return True

        developer_entity = None
        if developer:
            try:
                developer_entity = await (
                    self._client.force_get_entity
                    if (
                        developer in self._client.heroku_entity_cache
                        and getattr(
                            await self._client.get_entity(developer),
                            "left",
                            True,
                        )
                    )
                    else self._client.get_entity
                )(developer)
            except Exception:
                developer_entity = None

            if not isinstance(developer_entity, Channel):
                developer_entity = None

        modhelp = []
        mod_doc = ""

        if instance.__doc__:
            mod_doc += (
                "<i>\n<tg-emoji emoji-id=5879813604068298387>ℹ️</tg-emoji>"
                f" {utils.escape_html(inspect.getdoc(instance))}</i>\n\n"
            )

        subscribe = ""
        subscribe_markup = None

        depends_from = []
        for key in dir(instance):
            value = getattr(instance, key)
            if isinstance(value, loader.Library):
                depends_from.append(
                    "<tg-emoji emoji-id=5197195523794157505>▫️</tg-emoji>"
                    " <code>{}</code> <b>{}</b> <code>{}</code>".format(
                        value.__class__.__name__,
                        self.strings["by"],
                        (
                            value.developer
                            if isinstance(getattr(value, "developer", None), str)
                            else "Unknown"
                        ),
                    )
                )
        placeholders = utils.help_placeholders(
            getattr(getattr(instance, "__class__"), "__name__"), self
        )

        depends_from = (
            self.strings["depends_from"].format("\n".join(depends_from))
            if depends_from
            else ""
        )

        def loaded_msg(use_subscribe: bool = True):
            nonlocal modname, version, mod_doc, modhelp, placeholders, developer, origin, subscribe, blob_link, depends_from
            return self.strings["loaded"].format(
                modname.strip(),
                version,
                mod_doc if mod_doc else "",
                "<blockquote expandable>{}</blockquote>".format("\n".join(modhelp)),
                "\n<blockquote expandable>{}</blockquote>".format(
                    "\n".join(placeholders)
                ),
                developer if not subscribe or not use_subscribe else "",
                depends_from,
                (
                    self.strings["modlink"].format(origin)
                    if origin != "<string>" and self.config["share_link"]
                    else ""
                ),
                blob_link,
                subscribe if use_subscribe else "",
            )

        if developer:
            if developer.startswith("@") and developer not in self.get(
                "do_not_subscribe", []
            ):
                if (
                    developer_entity
                    and getattr(developer_entity, "left", True)
                    and self._db.get(main.__name__, "suggest_subscribe", True)
                ):
                    subscribe = self.strings["suggest_subscribe"].format(
                        f"@{utils.escape_html(developer_entity.username)}"
                    )
                    subscribe_markup = [
                        {
                            "text": self.strings["subscribe"],
                            "callback": self._inline__subscribe,
                            "args": (
                                developer_entity.id,
                                functools.partial(loaded_msg, use_subscribe=False),
                                True,
                            ),
                        },
                        {
                            "text": self.strings["no_subscribe"],
                            "callback": self._inline__subscribe,
                            "args": (
                                developer,
                                functools.partial(loaded_msg, use_subscribe=False),
                                False,
                            ),
                        },
                    ]

            developer = self.strings["developer"].format(utils.escape_html(developer))
        else:
            developer = ""

        banner_kwargs = {}
        if (
            self.config["show_banner"]
            and not subscribe_markup
            and not message.document
            or message.web_preview
        ):
            try:
                banner_url = self._get_banner_url(doc)
                if banner_url:
                    banner_kwargs = {
                        "file": InputMediaWebPage(banner_url, optional=True),
                        "invert_media": True,
                    }
            except Exception:
                pass

        if any(
            line.replace(" ", "") == "#scope:disable_onload_docs"
            for line in doc.splitlines()
        ):
            await utils.answer(
                message,
                loaded_msg(),
                reply_markup=subscribe_markup,
                **banner_kwargs,
            )
            return True

        for _name, fun in sorted(
            instance.commands.items(),
            key=lambda x: x[0],
        ):
            modhelp.append(
                "{} <code>{}{}</code> {}".format(
                    f"{self.config['command_emoji']}",
                    utils.escape_html(self.get_prefix()),
                    _name,
                    (
                        utils.escape_html(inspect.getdoc(fun))
                        if fun.__doc__
                        else self.strings["undoc"]
                    ),
                )
            )

        if self.inline.init_complete:
            for _name, fun in sorted(
                instance.inline_handlers.items(),
                key=lambda x: x[0],
            ):
                modhelp.append(
                    self.strings["ihandler"].format(
                        f"@{self.inline.bot_username} {_name}",
                        (
                            utils.escape_html(inspect.getdoc(fun))
                            if fun.__doc__
                            else self.strings["undoc"]
                        ),
                    )
                )

        try:
            await utils.answer(
                message,
                loaded_msg(),
                reply_markup=subscribe_markup,
                **banner_kwargs,
            )
        except MediaCaptionTooLongError:
            await message.reply(loaded_msg(False))

        return True

    async def _inline__subscribe(
        self,
        call: InlineCall,
        entity: int,
        msg: typing.Callable[[], str],
        subscribe: bool,
    ):
        if not subscribe:
            self.set("do_not_subscribe", self.get("do_not_subscribe", []) + [entity])
            await utils.answer(call, msg())
            await call.answer(self.strings["not_subscribed"])
            return

        await self._client(JoinChannelRequest(entity))
        await utils.answer(call, msg())
        await call.answer(self.strings["subscribed"])

    @loader.command(alias="ulm")
    async def unloadmod(self, message: Message):
        if not (raw_args := utils.get_args_raw(message)):
            await utils.answer(message, self.strings["no_class"])
            return

        args = raw_args
        force = False
        first_line = args.split("\n", 1)[0].strip()
        if first_line == "-f":
            force = True
            rest = args.split("\n", 1)
            args = rest[1].strip() if len(rest) > 1 else ""
        elif args.startswith("-f "):
            force = True
            args = args[3:].strip()

        if not args:
            await utils.answer(message, self.strings["no_class"])
            return

        raw_list = re.split(r"[,\n]", args)
        modules = [m.strip() for m in raw_list if m.strip()]

        if not modules:
            await utils.answer(message, self.strings["no_class"])
            return

        if len(modules) == 1:
            if not self.lookup(modules[0]):
                suggestions = self._get_unload_suggestions(modules[0])
                if suggestions:
                    await self.inline.form(
                        self.strings["unload_suggestions"].format(
                            utils.escape_html(modules[0])
                        ),
                        message=message,
                        reply_markup=[
                            [
                                {
                                    "text": label,
                                    "callback": self._inline__unload_suggested,
                                    "args": (classname, force),
                                }
                            ]
                            for classname, label in suggestions
                        ]
                        + [
                            [
                                {
                                    "text": self.strings["cancel"].replace("🚫", "❌"),
                                    "action": "close",
                                }
                            ]
                        ],
                        silent=True,
                    )
                    return

            msg = await self.unload_module(modules[0], force=force)
        else:
            success = []
            errors = []
            msg = ""
            for module in modules:
                status = await self.unload_module(module, force=force)
                if "❌" in status or "🚫" in status or "😖" in status:
                    if "💡" in status:
                        status = status.split("<code>")[0]

                    errors.append(f"<code>{module}</code> — {status}")
                else:
                    success.append(
                        f"<code>{module}</code> (⚠️)"
                        if "⚠️" in status
                        else f"<code>{module}</code>"
                    )

            if success:
                msg += self.strings["modules_unloaded"].format(
                    unloaded_num=len(success), unloaded=", ".join(success)
                )
            if errors:
                msg += "\n" + self.strings["modules_not_unloaded"].format(
                    not_unloaded=len(errors),
                    errors="\n".join(errors),
                )

        await utils.answer(message, msg)

    def _get_unload_suggestions(
        self,
        query: str,
        limit: int = 3,
    ) -> list[tuple[str, str]]:
        query = query.lower()
        scored = []

        for module in self.allmodules.modules:
            if self._is_core_module(module):
                continue

            classname = module.__class__.__name__
            public_name = str(getattr(module, "name", "") or module.strings["name"])
            names = {
                classname,
                classname[:-3] if classname.endswith("Mod") else classname,
                public_name,
            }
            score = max(
                difflib.SequenceMatcher(None, query, name.lower()).ratio()
                for name in names
                if name
            )
            label = public_name
            scored.append((score, classname.lower(), classname, label))

        return [
            (classname, label)
            for _, _, classname, label in sorted(scored, reverse=True)[:limit]
        ]

    def _is_core_module(self, module) -> bool:
        origin = getattr(module, "__origin__", "")
        return isinstance(origin, str) and origin.startswith("<core")

    async def _inline__unload_suggested(
        self,
        call: InlineCall,
        module: str,
        force: bool = False,
    ):
        await call.edit(await self.unload_module(module, force=force))

    async def unload_module(self, module: str, force: bool = False) -> str:
        target_lower = module.lower()
        loaded_modules = getattr(self.allmodules, "modules", ()) or ()
        matching_external = next(
            (
                mod
                for mod in loaded_modules
                if not self._is_core_module(mod)
                and target_lower
                in (
                    str(getattr(mod, "name", "") or "").lower(),
                    mod.__class__.__name__.lower(),
                )
            ),
            None,
        )
        instance = matching_external or self.lookup(module)

        if (
            instance
            and self._is_core_module(instance)
            and not getattr(self.allmodules, "_remove_core_protection", False)
        ):
            return self.strings["unload_core"].format(module)

        if instance and issubclass(instance.__class__, loader.Library):
            return self.strings["cannot_unload_lib"]

        timed_out: list[str] = []
        unload_kwargs = {}
        if loader._callable_accepts_kwarg(
            self.allmodules.unload_module, "timed_out"
        ):
            unload_kwargs["timed_out"] = timed_out
        if loader._callable_accepts_kwarg(
            self.allmodules.unload_module, "save_config"
        ):
            unload_kwargs["save_config"] = not force

        try:
            worked = await self.allmodules.unload_module(module, **unload_kwargs)
        except CoreUnloadError:
            return self.strings["unload_core"].format(module)

        if "timed_out" not in unload_kwargs:
            raw_timed_out = getattr(self.allmodules, "_last_unload_timed_out", ())
            if isinstance(raw_timed_out, (list, tuple, set)):
                timed_out.extend(raw_timed_out)

        if not self.allmodules.secure_boot:
            self.set(
                "loaded_modules",
                {
                    mod: link
                    for mod, link in self.get("loaded_modules", {}).items()
                    if mod not in worked
                },
            )

        if worked:
            unloaded_names = ", ".join(
                [(mod[:-3] if mod.endswith("Mod") else mod) for mod in worked]
            )
            if timed_out:
                msg = self.strings["unloaded_timeout"].format(
                    "<tg-emoji emoji-id=5355133243773435190>⚠️</tg-emoji>",
                    unloaded_names,
                )
            else:
                msg = self.strings["unloaded"].format(
                    "<tg-emoji emoji-id=5784993237412351403>✅</tg-emoji>",
                    unloaded_names,
                )
        else:
            msg = self.strings["not_unloaded"]
        for mod_name in worked:
            utils.unregister_placeholders(mod_name)

        if force and worked:
            try:
                protected_owners = set()
                for loaded_obj in (
                    *(getattr(self.allmodules, "modules", ()) or ()),
                    *(getattr(self.allmodules, "libraries", ()) or ()),
                ):
                    cls_name = getattr(loaded_obj.__class__, "__name__", "")
                    if isinstance(cls_name, str) and cls_name:
                        protected_owners.add(cls_name.lower())
                        if self._is_core_module(loaded_obj) and cls_name.endswith("Mod"):
                            base_core = cls_name[:-3].lower()
                            if base_core:
                                protected_owners.add(base_core)
                    pub_name = getattr(loaded_obj, "name", None)
                    if isinstance(pub_name, str) and pub_name:
                        protected_owners.add(pub_name.lower())

                candidates = set()
                for mod_name in worked:
                    if not isinstance(mod_name, str) or not mod_name:
                        continue
                    base = mod_name[:-3] if mod_name.endswith("Mod") else mod_name
                    for cand in (mod_name.lower(), base.lower()):
                        if cand:
                            candidates.add(cand)

                for key in list(self._db.keys()):
                    if not isinstance(key, str):
                        continue
                    low = key.lower()
                    if low in {"heroku", "ratko"} or low.startswith(
                        ("heroku.", "ratko.", "heroku_", "ratko_")
                    ):
                        continue
                    if any(
                        low == owner
                        or low.startswith(owner + ".")
                        or low.startswith(owner + "_")
                        for owner in protected_owners
                    ):
                        continue
                    if any(
                        low == c
                        or low.startswith(c + ".")
                        or low.startswith(c + "_")
                        for c in candidates
                    ):
                        try:
                            del self._db[key]
                        except Exception:
                            pass

                try:
                    self._db.save()
                except Exception:
                    logger.debug(
                        "Failed to save DB after force-unload cleanup", exc_info=True
                    )
            except Exception:
                logger.exception("Failed to cleanup DB for force unload")

        return msg

    @loader.command()
    async def clearmodules(self, message: Message):
        await self.inline.form(
            self.strings["confirm_clearmodules"],
            message,
            reply_markup=[
                {
                    "text": self.strings["clearmodules"],
                    "callback": self._inline__clearmodules,
                },
                {
                    "text": self.strings["cancel"],
                    "action": "close",
                },
            ],
        )

    @loader.command()
    async def addrepo(self, message: Message):
        if not (args := utils.get_args_raw(message)) or (
            not utils.check_url(args) and not utils.check_url(f"https://{args}")
        ):
            await utils.answer(message, self.strings["no_repo"])
            return

        if args.endswith("/"):
            args = args[:-1]

        if not args.startswith("https://") and not args.startswith("http://"):
            args = f"https://{args}"

        try:
            content = await utils.run_sync(
                fetch_text,
                f"{args}/full.txt",
                auth=self.config["basic_auth"],
                trusted_url=self.config["MODULES_REPO"],
            )
            if not content.strip():
                raise ValueError
        except Exception:
            await utils.answer(message, self.strings["no_repo"])
            return

        if args in self.config["ADDITIONAL_REPOS"]:
            await utils.answer(message, self.strings["repo_exists"].format(args))
            return

        self.config["ADDITIONAL_REPOS"] += [args]

        await utils.answer(message, self.strings["repo_added"].format(args))

    @loader.command()
    async def delrepo(self, message: Message):
        if not (args := utils.get_args_raw(message)) or not utils.check_url(args):
            await utils.answer(message, self.strings["no_repo"])
            return

        if args.endswith("/"):
            args = args[:-1]

        if args not in self.config["ADDITIONAL_REPOS"]:
            await utils.answer(message, self.strings["repo_not_exists"])
            return

        self.config["ADDITIONAL_REPOS"].remove(args)

        await utils.answer(message, self.strings["repo_deleted"].format(args))

    async def _inline__clearmodules(self, call: InlineCall):
        # Multiple accounts share this directory, including bytecode and packs.
        suffix = f"_{self._client.tg_id}.py"
        if os.path.isdir(loader.LOADED_MODULES_DIR):
            with os.scandir(loader.LOADED_MODULES_DIR) as entries:
                for entry in entries:
                    if not entry.name.endswith(suffix) or entry.name.startswith("_"):
                        continue
                    try:
                        if entry.is_file(follow_symlinks=False) or entry.is_symlink():
                            os.remove(entry.path)
                    except FileNotFoundError:
                        pass
                    except OSError as exc:
                        logger.warning(
                            "Failed to remove module file %s: %s", entry.path, exc
                        )

        self.set("loaded_modules", {})
        await utils.answer(call, self.strings["all_modules_deleted"])
        await self.lookup("Updater").restart_common(call)

    def _sync_aliases_from_settings(self):
        settings = self.lookup("settings")
        stored_aliases = settings.get("aliases", {}) if settings else None
        if isinstance(stored_aliases, dict):
            if isinstance(getattr(self.allmodules, "aliases", None), dict):
                self.allmodules.aliases.clear()
            for alias, cmd in stored_aliases.items():
                if not isinstance(alias, str) or not isinstance(cmd, str):
                    continue
                parts = cmd.split(maxsplit=1)
                if parts:
                    self.allmodules.add_alias(alias, *parts)

    async def _update_modules(self):
        def _is_still_active() -> bool:
            if getattr(self, "_unloading", False):
                return False
            mods = getattr(self.allmodules, "modules", None)
            if isinstance(mods, list) and self not in mods:
                return False
            return True

        ready_event = getattr(self.allmodules, "_ready_event", None)
        if isinstance(ready_event, asyncio.Event):
            await ready_event.wait()

        if not _is_still_active():
            return

        if getattr(self, "_skip_update_modules", False) is True:
            try:
                self._sync_aliases_from_settings()
            except Exception:
                logger.exception("Failed to sync aliases after core reload")
            finally:
                if _is_still_active():
                    self.fully_loaded = True
            return

        self._secure_boot = False
        stage2_started = False
        cancelled = False

        try:
            is_secure_boot = (
                bool(self._db.get(loader.__name__, "secure_boot", False))
                or getattr(self.allmodules, "secure_boot", False) is True
            )

            if is_secure_boot:
                self._db.set(loader.__name__, "secure_boot", False)
                self._secure_boot = True
            else:
                stage2_started = True
                # Stage 2a: load and initialize local external modules from disk.
                register_external = getattr(self.allmodules, "register_external", None)
                init_external = getattr(
                    self.allmodules, "init_external_modules", None
                )
                loaded_external = []
                if inspect.iscoroutinefunction(register_external):
                    loaded_external = await register_external()
                if loaded_external and callable(init_external):
                    init_res = init_external(loaded_external)
                    if inspect.isawaitable(init_res):
                        await init_res

                if not _is_still_active():
                    return

                # Stage 2b: optional remote auto-update from saved URLs.
                if self.config["auto_update_modules"]:
                    # Re-installing modules from their source links on every
                    # boot silently executes remote code without any owner
                    # action: a compromised module repo would mean RCE on
                    # restart. That is why this is opt-in. Modules are still
                    # loaded from their local copies (loaded_modules/);
                    # updates are installed explicitly via .dlmod
                    raw_todo = await self._get_modules_to_load()
                    todo = dict(raw_todo) if isinstance(raw_todo, dict) else {}

                    try:
                        sig = inspect.signature(self.download_and_install)
                        accepts_boot_update = "boot_update" in sig.parameters or any(
                            p.kind == inspect.Parameter.VAR_KEYWORD
                            for p in sig.parameters.values()
                        )
                    except (TypeError, ValueError):
                        accepts_boot_update = True

                    for name, mod in todo.items():
                        if not _is_still_active():
                            return
                        current_loaded = self.get("loaded_modules", None)
                        if isinstance(current_loaded, dict):
                            current_val = current_loaded.get(name)
                            norm_current = (
                                current_val.strip()
                                if isinstance(current_val, str)
                                else current_val
                            )
                            norm_mod = mod.strip() if isinstance(mod, str) else mod
                            if norm_current != norm_mod:
                                logger.debug(
                                    "Skipping boot update for %s: DB entry changed during startup",
                                    name,
                                )
                                continue
                        try:
                            if accepts_boot_update:
                                await self.download_and_install(
                                    mod, name=name, boot_update=True
                                )
                            else:
                                await self.download_and_install(mod, name=name)
                        except Exception:
                            logger.exception(
                                "Failed to boot-update external module %s (%s)",
                                name,
                                mod,
                            )

                    if not _is_still_active():
                        return
                    self.update_modules_in_db()
        except asyncio.CancelledError:
            cancelled = True
            raise
        except Exception:
            logger.exception("Failed to finish boot module update")
        finally:
            active = _is_still_active()
            if not cancelled and (active or stage2_started):
                target_loader = self
                if not active:
                    with contextlib.suppress(AttributeError):
                        looked_up = self.lookup("loader")
                        if looked_up:
                            target_loader = looked_up

                try:
                    sync_aliases = getattr(
                        target_loader, "_sync_aliases_from_settings", None
                    )
                    if callable(sync_aliases):
                        sync_aliases()
                    else:
                        self._sync_aliases_from_settings()
                except Exception:
                    logger.exception("Failed to sync aliases after boot module update")

                if active:
                    self.fully_loaded = True
                elif target_loader is not self:
                    target_loader.fully_loaded = True

                with contextlib.suppress(AttributeError):
                    if updater := self.lookup("Updater"):
                        await updater.full_restart_complete(self._secure_boot)

    def flush_cache(self) -> int:
        """Flush the cache of links to modules"""
        count = sum(map(len, self._links_cache.values()))
        self._links_cache = {}
        return count

    def inspect_cache(self) -> int:
        """Inspect the cache of links to modules"""
        return sum(map(len, self._links_cache.values()))

    async def reload_core(self) -> int:
        """Forcefully reload all core modules"""
        self.fully_loaded = False
        set_secure_boot = False

        if getattr(self, "_secure_boot", False):
            self._db.set(loader.__name__, "secure_boot", True)
            set_secure_boot = True

        original_origins: list[tuple[object, str]] = []
        if not self._db.get(main.__name__, "remove_core_protection", False):
            for module in list(self.allmodules.modules):
                origin = getattr(module, "__origin__", "")
                if isinstance(origin, str) and origin.startswith("<core"):
                    original_origins.append((module, origin))
                    module.__origin__ = "<reload-core>"

        ready_event = asyncio.Event()
        self.allmodules._ready_event = ready_event
        new_loader_instance = None
        initialized = 0
        try:
            loaded = await self.allmodules.register_all(no_external=True)
            for instance in loaded:
                if (
                    isinstance(instance, LoaderMod)
                    or instance.__class__.__name__ == "LoaderMod"
                ):
                    instance._skip_update_modules = True
                    new_loader_instance = instance
                try:
                    self.allmodules.send_config_one(instance)
                except Exception:
                    logger.exception(
                        "Failed to configure reloaded core module %s", instance
                    )
                    if instance in self.allmodules.modules:
                        self.allmodules.modules.remove(instance)
                    if hasattr(self.allmodules, "_lookup_cache"):
                        del self.allmodules._lookup_cache
                    with contextlib.suppress(Exception):
                        await self.allmodules._shutdown_module(
                            instance, "failed core reload"
                        )
                    continue
                try:
                    await self.allmodules.send_ready_one(
                        instance,
                        no_self_unload=False,
                        from_dlmod=False,
                    )
                except Exception:
                    logger.exception(
                        "Failed to initialize reloaded core module %s", instance
                    )
                    continue
                initialized += 1
        finally:
            for module, orig_origin in original_origins:
                if getattr(module, "__origin__", None) == "<reload-core>":
                    module.__origin__ = orig_origin
            if set_secure_boot:
                self._db.set(loader.__name__, "secure_boot", False)
            ready_event.set()
            self.fully_loaded = True
            with contextlib.suppress(AttributeError):
                looked_up = self.lookup("loader")
                if looked_up:
                    looked_up.fully_loaded = True
                    if set_secure_boot:
                        looked_up._secure_boot = True
            if new_loader_instance is not None:
                new_loader_instance.fully_loaded = True
                if set_secure_boot:
                    new_loader_instance._secure_boot = True

        return initialized

    @loader.command()
    async def mlcmd(self, message: Message):
        """| send module via file"""
        if not (args := utils.get_args_raw(message)):
            await utils.answer(message, self.strings["args"])
            return

        await utils.answer(message, self.strings["ml_load_module"])

        def _mod_strings_name(module) -> str:
            strings = getattr(module, "strings", None)
            if callable(strings):
                try:
                    return str(strings("name"))
                except (KeyError, AttributeError, TypeError):
                    pass
            elif isinstance(strings, dict):
                val = strings.get("name")
                if val is not None:
                    return str(val)
            return str(getattr(module, "name", module.__class__.__name__))

        exact = True
        if not (
            class_name := next(
                (
                    _mod_strings_name(module)
                    for module in self.allmodules.modules
                    if args.lower()
                    in {
                        _mod_strings_name(module).lower(),
                        module.__class__.__name__.lower(),
                    }
                ),
                None,
            )
        ):
            if not (
                class_name := next(
                    reversed(
                        sorted(
                            [
                                _mod_strings_name(module).lower()
                                for module in self.allmodules.modules
                            ]
                            + [
                                module.__class__.__name__.lower()
                                for module in self.allmodules.modules
                            ],
                            key=lambda x: difflib.SequenceMatcher(
                                None,
                                args.lower(),
                                x,
                            ).ratio(),
                        )
                    ),
                    None,
                )
            ):
                await utils.answer(message, self.strings["404"])
                return

            exact = False

        try:
            module = self.lookup(class_name)
            sys_module = inspect.getmodule(module)
        except Exception:
            await utils.answer(message, self.strings["404"])
            return

        module_data = sys_module.__loader__.data
        if isinstance(module_data, str):
            module_data = module_data.encode("utf-8")

        module_doc = (
            module_data.decode("utf-8", errors="ignore")
            if isinstance(module_data, (bytes, bytearray))
            else str(module_data)
        )

        if any(
            line.replace(" ", "") == "#scope:no_ml" for line in module_doc.splitlines()
        ):
            await utils.answer(
                message,
                self.strings["no_ml"].format(utils.escape_html(class_name)),
            )
            return

        link = module.__origin__

        text = (
            self.strings["link"].format(
                class_name=utils.escape_html(class_name),
                url=link,
                not_exact=self.strings["not_exact"] if not exact else "",
                prefix=utils.escape_html(self.get_prefix()),
            )
            if utils.check_url(link)
            else self.strings["file"].format(
                class_name=utils.escape_html(class_name),
                not_exact=self.strings["not_exact"] if not exact else "",
                prefix=utils.escape_html(self.get_prefix()),
            )
        )

        file = io.BytesIO(module_data)
        file.name = f"{class_name}.py"
        file.seek(0)

        await utils.answer(
            message,
            text,
            file=file,
            reply_to=getattr(message, "reply_to_msg_id", None),
        )
