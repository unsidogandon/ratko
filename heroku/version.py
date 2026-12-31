"""Represents current userbot version"""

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

# Ratko modifications, 2026

__version__ = (6, 6, 6)

PROJECT_NAME = "Ratko"
REPO_URL = "https://github.com/unsidogandon/ratko"
REPO_API_URL = "https://api.github.com/repos/unsidogandon/ratko"
DEFAULT_BRANCH = "main"

import os
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parent.parent

NO_GIT = any(
    os.environ.get(variable) == "1"
    for variable in ("HEROKU_NO_GIT", "RATKO_NO_GIT")
) or not (_REPO_ROOT / ".git").exists()


def _read_git_branch(repo_root: Path) -> str:
    """Read the active branch name from .git/HEAD without importing GitPython."""
    try:
        dot_git = repo_root / ".git"
        if dot_git.is_file():
            raw = dot_git.read_text(encoding="utf-8").strip()
            first_line = raw.splitlines()[0].strip() if raw else ""
            if not first_line.startswith("gitdir:"):
                return DEFAULT_BRANCH
            git_dir_str = first_line[len("gitdir:") :].strip()
            if not git_dir_str:
                return DEFAULT_BRANCH
            git_dir = Path(git_dir_str)
            if not git_dir.is_absolute():
                git_dir = (repo_root / git_dir).resolve()
        elif dot_git.is_dir():
            git_dir = dot_git
        else:
            return DEFAULT_BRANCH

        head = (git_dir / "HEAD").read_text(encoding="utf-8").strip()
        if head.startswith("ref:"):
            target = head[len("ref:") :].strip()
            prefix = "refs/heads/"
            if target.startswith(prefix):
                return target[len(prefix) :].strip() or DEFAULT_BRANCH
    except (OSError, UnicodeError, ValueError):
        return DEFAULT_BRANCH
    return DEFAULT_BRANCH


if configured_branch := os.environ.get("RATKO_BRANCH"):
    branch = configured_branch
elif NO_GIT:
    branch = DEFAULT_BRANCH
else:
    branch = _read_git_branch(_REPO_ROOT)


def __getattr__(name: str):
    if name == "git":
        if NO_GIT:
            return None
        import git as _git

        globals()["git"] = _git
        return _git
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
