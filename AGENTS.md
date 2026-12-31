# AGENTS.md

## Project & Compatibility Rules

- **Ratko** is a Telegram userbot forked from `coddrago/Heroku` (`beta` branch), paired with its own `herokutl` fork (`unsidogandon/ratko-tl`, pinned in `requirements.txt`).
- **Keep `heroku` internal names**: the Python package (`heroku/`) and database owner namespaces (`heroku.main`, `heroku.inline`, `heroku.forums`, `Heroku*Mod`, etc.) intentionally remain `heroku` for module, session, and backup compatibility. Do not rename them to `ratko` (see `_RATKO_OWNER_MIGRATIONS` in `heroku/database.py`).
- **Keep Ratko user-facing branding** (enforced by `tests/test_branding.py`):
  - Content channel title is `ratko-userbot` (migrated from `heroku-userbot`).
  - `RatkoFormatter` (`heroku/log.py`) rewrites `heroku.*` logger names to `ratko.*` while leaving `herokutl.*` intact.
  - Default module catalog is `https://raw.githubusercontent.com/unsidogandon/ratko/main`.
  - `heroku/modules/inline_stuff.py` and `heroku/modules/quickstart.py` must not contain `github.com/unsidogandon/ratko` links.
- **Upstream porting**: when porting fixes from `coddrago/Heroku`, do not adopt upstream's rich stack, installer, or branding — Ratko maintains its own independent rich stack (`heroku/utils/rich.py`, exteragram emoji handling) and installer (`install.sh`).
- **Python 3.10+ compatibility**: `.venv` runs Python 3.10 while `Dockerfile` uses Python 3.12. Avoid Python 3.11+-only APIs (e.g., use `getattr(code, "co_qualname", code.co_name)` rather than bare `code.co_qualname`, which `tests/test_branding.py` explicitly guards).

## Environment & Verification Commands

- Use `.venv/bin/python`. `pytest`, `flake8`, and `ruff` are not installed in `.venv`; the test suite uses stdlib `unittest`.
- **Do not run `python -m heroku` in this workspace** unless explicitly asked — live `sessions/`, `config-*.db` / `config-*.json`, and `loaded_modules/` may exist in the repo root.
- **Critical `unittest` quirks**:
  - `heroku/main.py` instantiates `ratko = Heroku()` and calls `argparse.ArgumentParser.parse_args()` at import time. Passing flags like `discover -s tests` or `-v` causes `SystemExit: 2` on tests that import `heroku.main`.
  - `tests/` has no `__init__.py`, so `python -m unittest tests/test_*.py` fails with `ModuleNotFoundError`.
- **Full test suite** (~45–50s; `test_runtime_lifecycle.py` takes most of the time):
  ```bash
  .venv/bin/python -c 'import sys, unittest; sys.argv = [sys.argv[0]]; suite = unittest.defaultTestLoader.discover("tests"); res = unittest.TextTestRunner(verbosity=1).run(suite); sys.exit(0 if res.wasSuccessful() else 1)'
  ```
- **Single test file** (do not append CLI flags like `-v`):
  ```bash
  PYTHONPATH=. .venv/bin/python tests/test_branding.py
  ```
- **Single test class or method** (safe for `heroku.main`-importing tests):
  ```bash
  PYTHONPATH=.:tests .venv/bin/python -c 'import sys, unittest; sys.argv = [sys.argv[0]]; res = unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromName("test_branding.BrandingTest.test_log_formatter_rebrands_internal_package")); sys.exit(0 if res.wasSuccessful() else 1)'
  ```
- **Offline sanity checks**:
  ```bash
  .venv/bin/python -m compileall -q heroku
  bash -n install.sh docker.sh banner.sh
  git diff --check
  ```

## Architecture & Invariants

- **Entrypoint & `DATA_ROOT`**: `heroku/__main__.py` resolves `DATA_ROOT` in order `--data-root` → `RATKO_DATA_ROOT` / `HEROKU_DATA_ROOT` → `/data` (if `DOCKER` env is set) → repo root, checks `.requirements_hash`, then starts `heroku.main`.
- **Runtime files under `DATA_ROOT`**: `sessions/` (`ratko-<id>.session`, `heroku-<id>-bot-<bot_id>.session`), `config.json` (API credentials), `config-<id>.db` (SQLite WAL with `owners` + `kv` tables storing `orjson`-serialized cells; auto-migrated from legacy `config-<id>.json` → `config-<id>.json.migrated`), `loaded_modules/` (third-party `.py`, `bytecode-cache/`, `core-langpacks/`), `ratko.log`.
- **Core modules (`heroku/modules/`)**: dynamically loaded, so do not rely on `Path(__file__)` to locate the repo root — use `Path(version.__file__).resolve().parent.parent` (see `heroku/modules/updater.py` and `tests/test_branding.py`).
- **Circular import**: `heroku.inline.core` participates in an import cycle that requires `heroku.main` to be imported first.
- **Inline bot & button index**:
  - Accessing `self.inline.bot` when the inline bot is stopped raises `InlineDownError(AttributeError)` (`heroku/types.py`), so `getattr(self.inline, "bot", None)` still works.
  - `InlineManager.prewarm_bot_client()` starts the bot MTProto handshake before module loading and is adopted in `register_manager()`.
  - `Events._iter_callback_buttons` (`heroku/inline/events.py`) caches a callback-data index over `_units`; mutations in `form.py`, `gallery.py`, `list.py`, etc. must invalidate `_callback_index`.
- **Startup & hot-path caches**:
  - **Two-stage boot**: `amain()` overlaps `InlineManager.register_manager()` with Stage 1 core loading (`register_all(None, no_external=True)` → core ready + restart Message #1), then Stage 2 loads local external modules asynchronously in `LoaderMod._update_modules()` via `register_external()` / `init_external_modules()` (+ restart Message #2).
  - **`.dlmod` local persistence**: `save_module_fs()` persists `http(s)://` modules to `loaded_modules/<Class>_<tg_id>.py`, `_register_modules()` restores their URL `__origin__` from the DB on boot, and `auto_update_modules=True` skips unchanged remote sources via normalized SHA-256 comparison.
  - `Database.get_nocopy()` is used on read-only hot paths; local persistence uses SQLite WAL with incremental `_dirty_keys` writes on debounced `_flush()` (`save(_incremental=True)`), full diff sync on explicit `save()`, `_saved_cells` storing 32-byte SHA-256 cell digests (`_restore_revision()` reloads the last committed snapshot directly from SQLite on local serialization errors), atomic temp-file replacement for migration/recovery, and fail-closed `_writes_blocked` on corrupt DB/Redis (lifted explicitly via `unblock_writes()` on validated restores, with an owner warning sent to Saved Messages `"me"` on boot when `_writes_blocked = True`). Backups remain JSON.
  - Language packs (`heroku/langpacks/*.yml`) are loaded lazily and cached as parsed JSON in `loaded_modules/core-langpacks/` so `ruamel.yaml` is not imported on warm start.
  - External modules are compiled through a SHA-256 marshal cache in `loaded_modules/bytecode-cache/`; module unload/reload must call `unregister_event_handlers` so Telethon handlers do not leak across reloads.
  - Reaction-only edits are filtered via `CommandDispatcher._message_states` (`keep_message_state`, enabled by default) so reactions do not re-execute commands.
- **Security invariants**:
  - `auto_update_modules` (`heroku/modules/loader.py`) defaults to `False` so boot loads local `loaded_modules/*.py` without executing freshly downloaded remote code.
  - `heroku/_internal.py` redacts registered secrets and token patterns from all logs via `RatkoFormatter`.
  - `heroku/secure/patcher.py` refuses unencrypted Unix-socket proxies unless `HEROKU_ALLOW_INSECURE_PROXY=1`.
- **Updates, CI & Docker**:
  - `.update` refuses dirty tracked trees and non-fast-forward histories (`git merge --ff-only`).
  - GitHub Actions runs the unittest suite, `compileall`, and shell syntax checks across a Python `3.10–3.15` matrix (`.github/workflows/tests.yml`).
  - Docker sets `DOCKER=true`, `RATKO_NO_GIT=1`, `HEROKU_NO_GIT=1`, `--no-git`, persists state in `/data`, and disables in-process `.update`.
  - Pushing to `main` triggers `.github/workflows/docker-deploy.yml`, which builds and pushes `ghcr.io/unsidogandon/ratko:latest`.

## Writing Tests

- Prefer avoiding full `heroku.main` startup in unit tests: `tests/test_runtime_performance.py`, `tests/test_runtime_lifecycle.py`, and `tests/test_runtime_cleanup.py` use `load_definition()` from `tests/test_runtime_performance.py` to execute real AST definitions with mocked external dependencies.
- Tests that must import `heroku.dispatcher`, `heroku.inline.*`, or `heroku.modules.loader` directly must put `import heroku.main  # noqa: F401` before those imports.
- Use `tempfile` defaults in tests — never hardcode host- or sandbox-specific temp directories such as `/tmp/opencode`.
- `.flake8` ignores `E501,E203,E701,ASN001,E231,E503,W503,E225,W504` and excludes `loaded_modules`.
