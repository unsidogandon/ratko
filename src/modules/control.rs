use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub async fn check_update(runtime: &mut crate::runtime::Runtime) -> Reply {
    if !Path::new(".git").exists() || !Path::new(".ratko/autoupdate").is_file() {
        return Ok(String::new());
    }
    let changed = tokio::task::spawn_blocking(|| {
        let git = |args: &[&str]| {
            Command::new("git")
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
        };
        if !git(&["fetch", "-q"]).is_ok_and(|o| o.status.success()) {
            return false;
        }
        git(&["rev-list", "--count", "HEAD..@{upstream}"]).is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    > 0
        })
    })
    .await?;
    if changed {
        return perform("update", runtime).await;
    }
    Ok(String::new())
}

#[derive(Clone, Copy)]
enum InstallMode {
    Update,
    Rollback(Option<u8>),
}

fn git_output(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
}

fn build_release() -> Result<PathBuf, String> {
    let status = Command::new("cargo")
        .args(["build", "--release", "--locked", "--bin", "ratko", "-j1"])
        .env_remove("API_HASH")
        .env_remove("RATKO_BOT_TOKEN")
        .env("CARGO_TARGET_DIR", "target")
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("Ошибка сборки. Подробности в терминале".into());
    }
    Ok(PathBuf::from("target/release/ratko"))
}

fn install(mode: InstallMode) -> Result<(), String> {
    let releases = Path::new(".ratko/releases");
    fs::create_dir_all(releases).map_err(|e| e.to_string())?;
    let prev = releases.join("previous");
    let source = match mode {
        InstallMode::Rollback(None) if prev.is_file() => prev.clone(),
        InstallMode::Rollback(steps) => {
            if Path::new(".git").exists() && Path::new("Cargo.toml").is_file() {
                let n = steps.unwrap_or(1);
                let target = format!("HEAD~{n}");
                let head_out =
                    git_output(&["rev-parse", "--verify", "HEAD"]).map_err(|e| e.to_string())?;
                if !head_out.status.success() {
                    return Err("Не удалось определить текущий коммит Git".into());
                }
                let prev_head = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
                let check =
                    git_output(&["rev-parse", "--verify", &target]).map_err(|e| e.to_string())?;
                if !check.status.success() {
                    return Err(format!("В истории Git нет {target}"));
                }
                let reset = git_output(&["reset", "--hard", &target]).map_err(|e| e.to_string())?;
                if !reset.status.success() {
                    return Err("Git не смог выполнить откат".into());
                }
                match build_release() {
                    Ok(bin) => bin,
                    Err(err) => {
                        let _ = git_output(&["reset", "--hard", &prev_head]);
                        return Err(format!("{err}. Состояние Git восстановлено"));
                    }
                }
            } else if prev.is_file() {
                prev.clone()
            } else {
                return Err("Нет предыдущей сборки".into());
            }
        }
        InstallMode::Update => {
            if !Path::new("Cargo.toml").is_file() {
                return Err("Для обновления нужна директория исходников".into());
            }
            if Path::new(".git").exists() {
                let status = Command::new("git")
                    .args(["pull", "--ff-only"])
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .status()
                    .map_err(|e| e.to_string())?;
                if !status.success() {
                    return Err("Git не смог выполнить fast-forward".into());
                }
            }
            build_release()?
        }
    };
    let temp = releases.join("next");
    fs::copy(source, &temp).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    let active = Path::new("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let active = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = releases.join("previous.tmp");
    fs::copy(active, &old).map_err(|e| e.to_string())?;
    fs::rename(old, prev).map_err(|e| e.to_string())?;
    fs::rename(temp, releases.join("current")).map_err(|e| e.to_string())?;
    Ok(())
}

fn parse_rollback_args(raw: &str) -> Result<(Option<u8>, bool), &'static str> {
    let mut steps = None;
    let mut force = false;
    for arg in raw.split_whitespace() {
        match arg {
            "-f" | "--force" | "confirm" => force = true,
            _ => {
                if steps.is_some() {
                    return Err("Укажи не более одного числа коммитов (1–10)");
                }
                let n = arg
                    .parse::<u8>()
                    .ok()
                    .filter(|n| (1..=10).contains(n))
                    .ok_or("Укажи число коммитов от 1 до 10")?;
                steps = Some(n);
            }
        }
    }
    Ok((steps, force))
}

fn source_url(s: &Settings) -> &str {
    s.options
        .get("Updater.GIT_ORIGIN_URL")
        .map(String::as_str)
        .map(str::trim)
        .filter(|u| {
            !u.is_empty()
                && (u.starts_with("https://") || u.starts_with("http://"))
                && !u.contains(['<', '>', '"', '\''])
                && !u.contains(char::is_whitespace)
        })
        .unwrap_or("https://github.com/unsidogandon/ratko")
}

fn read_changelog(base: &Path) -> String {
    let mut candidates = Vec::new();
    if !base.as_os_str().is_empty() {
        candidates.push(base.join("CHANGELOG.md"));
    }
    let cwd = PathBuf::from("CHANGELOG.md");
    if !candidates.contains(&cwd) {
        candidates.push(cwd);
    }
    for candidate in candidates {
        if let Ok(raw) = fs::read_to_string(&candidate) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let mut excerpt: String = trimmed.chars().take(2500).collect();
                if trimmed.chars().count() > 2500 {
                    excerpt.push('…');
                }
                return crate::rich::escape(&excerpt);
            }
        }
    }
    let mut repos = Vec::new();
    if !base.as_os_str().is_empty() {
        repos.push(base.to_path_buf());
    }
    let dot = PathBuf::from(".");
    if !repos.contains(&dot) {
        repos.push(dot);
    }
    for repo in repos {
        if !repo.join(".git").exists() {
            continue;
        }
        if let Ok(out) = Command::new("git")
            .args(["log", "-n", "8", "--oneline"])
            .current_dir(&repo)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<String> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| format!("• {}", crate::rich::escape(l)))
                .collect();
            if !lines.is_empty() {
                let joined = lines.join("\n");
                return joined.chars().take(2500).collect();
            }
        }
    }
    format!(
        "Ratko Rust {}\n• Меню настроек и NoNick\n• Фильтрация ответов через Grep\n• Репозитории WASM-модулей\n• Обновление и откат сборки",
        env!("CARGO_PKG_VERSION")
    )
}

pub(super) fn restarting(s: &Settings) -> String {
    s.label(
        "updater.restarting_caption",
        "🕗 <b>Твоя {} перезагружается...</b>",
    )
    .replace("{}", "Ratko")
}
pub(super) fn begin(
    rt: &mut crate::runtime::Runtime,
    target: crate::runtime::RestartTarget,
    secure: bool,
) {
    rt.notice = Some(crate::runtime::Restart {
        target,
        started: std::time::Instant::now(),
        secure,
        modules: rt.plugins.items.len(),
    });
    rt.restart = true;
}
async fn perform_install(mode: InstallMode, runtime: &mut crate::runtime::Runtime) -> Reply {
    match tokio::task::spawn_blocking(move || install(mode)).await? {
        Ok(()) => {
            runtime.reload_binary = true;
            runtime.restart = true;
            Ok("✅ <b>Сборка установлена. Перезапускаюсь…</b>".into())
        }
        Err(e) => Ok(format!("🚫 {}", crate::rich::escape(&e))),
    }
}
pub(super) async fn perform(cmd: &str, runtime: &mut crate::runtime::Runtime) -> Reply {
    match cmd {
        "ubstop" => {
            runtime.stop = true;
            Ok("Твоя ☃️ остановлена!".into())
        }
        "update" => perform_install(InstallMode::Update, runtime).await,
        "rollback" => perform_install(InstallMode::Rollback(None), runtime).await,
        _ => Err("Неизвестное действие".into()),
    }
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "restart" {
        let mut secure = false;
        let mut force = false;
        for arg in ctx.args.split_whitespace() {
            match arg {
                "-sb" | "--secure-boot" => secure = true,
                "-f" | "--force" | "confirm" => force = true,
                _ => {}
            }
        }
        if !force && ctx.runtime.bot.is_some() {
            return config::open(&ctx, if secure { "restart-safe" } else { "restart" }).await;
        }
        let peer = ctx
            .msg
            .peer_ref()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Чат недоступен")?;
        begin(
            ctx.runtime,
            crate::runtime::RestartTarget::Chat(peer, ctx.msg.id()),
            secure,
        );
        return Ok(restarting(ctx.settings));
    }
    if ctx.cmd == "autoupdate" {
        let flag = Path::new(".ratko/autoupdate");
        if flag.exists() {
            fs::remove_file(flag)?;
            return Ok("🚫 Автообновление отключено".into());
        }
        if !Path::new(".git").exists() {
            return Ok(
                "🚫 Для автообновления нужен Git-репозиторий Rust-версии с настроенной веткой"
                    .into(),
            );
        }
        fs::write(flag, [])?;
        return Ok("✅ Автообновление включено. Проверка каждый час.".into());
    }
    match ctx.cmd {
        "limits" => {
            return Ok(format!(
                "10 команд за 10 секунд. Пропущено: {}",
                ctx.runtime.skipped
            ));
        }
        "source" => {
            let url = source_url(ctx.settings);
            return Ok(format!(
                "<tg-emoji emoji-id=5208634061085492935>📖</tg-emoji> <b>Исходный код Ratko можно прочитать</b> <a href=\"{}\">здесь</a>",
                crate::rich::escape(url)
            ));
        }
        "changelog" => {
            let base = ctx.runtime.base.clone();
            let body = tokio::task::spawn_blocking(move || read_changelog(&base)).await?;
            return Ok(format!(
                "<tg-emoji emoji-id=5434144690511290129>📰</tg-emoji> <b>Список изменений:</b>\n<blockquote expandable>{body}</blockquote>"
            ));
        }
        "rollback" => {
            let (steps, force) = match parse_rollback_args(ctx.args) {
                Ok(v) => v,
                Err(msg) => return Ok(format!("🚫 {msg}")),
            };
            if !force {
                if steps.is_none() && ctx.runtime.bot.is_some() {
                    return config::open(&ctx, "rollback").await;
                }
                let p = crate::rich::escape(&ctx.settings.prefix.to_string());
                return Ok(match steps {
                    Some(n) => format!(
                        "Подтвердите откат на {n} коммит(-а/-ов): <code>{p}rollback {n} -f</code>"
                    ),
                    None => format!("Подтвердите действие: <code>{p}rollback -f</code>"),
                });
            }
            if steps.is_some() || !Path::new(".ratko/releases/previous").is_file() {
                let _ = ctx.msg.edit("↩️ Откатываю Ratko Rust…").await;
            }
            return perform_install(InstallMode::Rollback(steps), ctx.runtime).await;
        }
        _ => {}
    }
    if !matches!(ctx.args, "-f" | "--force" | "confirm") {
        if ctx.runtime.bot.is_some() {
            return config::open(&ctx, ctx.cmd).await;
        }
        return Ok(format!(
            "Подтвердите действие: <code>{}{} -f</code>",
            crate::rich::escape(&ctx.settings.prefix.to_string()),
            ctx.cmd
        ));
    }
    if ctx.cmd == "update" {
        ctx.msg.edit("🧭 Собираю Ratko Rust…").await?
    }
    perform(ctx.cmd, ctx.runtime).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_args_validation() {
        assert_eq!(parse_rollback_args(""), Ok((None, false)));
        assert_eq!(parse_rollback_args("-f"), Ok((None, true)));
        assert_eq!(parse_rollback_args("3"), Ok((Some(3), false)));
        assert_eq!(parse_rollback_args("-f 5"), Ok((Some(5), true)));
        assert_eq!(parse_rollback_args("10 confirm"), Ok((Some(10), true)));
        assert!(parse_rollback_args("0").is_err());
        assert!(parse_rollback_args("11").is_err());
        assert!(parse_rollback_args("1 2").is_err());
        assert!(parse_rollback_args("abc").is_err());
    }

    #[test]
    fn source_url_reads_option_with_fallback() {
        let mut s: Settings =
            serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap();
        assert_eq!(source_url(&s), "https://github.com/unsidogandon/ratko");
        s.options.insert(
            "Updater.GIT_ORIGIN_URL".into(),
            "https://github.com/example/custom-ratko".into(),
        );
        assert_eq!(source_url(&s), "https://github.com/example/custom-ratko");
        s.options.insert(
            "Updater.GIT_ORIGIN_URL".into(),
            "javascript:alert(1)".into(),
        );
        assert_eq!(source_url(&s), "https://github.com/unsidogandon/ratko");
    }

    #[test]
    fn changelog_reads_file_and_escapes_html() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("CHANGELOG.md"),
            "## v1.0\n- Fixed <bug> & more",
        )
        .unwrap();
        let text = read_changelog(dir.path());
        assert!(text.contains("Fixed &lt;bug&gt; &amp; more"));
    }
}
