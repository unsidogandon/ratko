use super::*;
use crate::rich::escape;
use grammers_session::types::PeerId;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

const CLASSIC: &str = "<blockquote>влд: {me}</blockquote>
про ратко
<blockquote>ос {os}
версия платформа
{version}     {platform}</blockquote>
<blockquote>ping           uptime
{ping_emoji}{ping}  ✨{uptime}</blockquote>
остальное
<blockquote>upd: {upd}
использование цп: {cpu_usage}
использование оперативы: {ram_usage}
своп: {swap_usage}
ос: {os}
ядрышко: {kernel}
проц: {cpu}</blockquote>";

pub(super) fn uptime(s: u64) -> String {
    let time = format!("{}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60);
    if s < 86400 {
        time
    } else {
        format!("{} day(s), {time}", s / 86400)
    }
}
fn cpu() -> Option<(u64, u64)> {
    let data = fs::read_to_string("/proc/stat").ok()?;
    let ticks = data
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((
        ticks.iter().sum(),
        ticks.get(3)? + ticks.get(4).copied().unwrap_or(0),
    ))
}
fn memory(status: &str, key: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
}
pub(super) fn file(path: &str) -> String {
    fs::read_to_string(path)
        .map(|s| escape(s.trim()))
        .unwrap_or_else(|_| "—".into())
}
pub(super) fn format_template(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((key, tail)) = after.split_once('}') else {
            break;
        };
        out.push_str(before);
        if let Some((_, v)) = values.iter().find(|(k, _)| *k == key) {
            out.push_str(v)
        } else {
            out.push_str(&format!("{{{key}}}"))
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}
fn resolve_git_dir(base: &Path) -> Option<PathBuf> {
    let dot_git = base.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let path = raw.trim().strip_prefix("gitdir:")?.trim();
        let candidate = Path::new(path);
        return Some(if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            base.join(candidate)
        });
    }
    None
}
fn git_short_hash_in(base: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(base)?;
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    let hash = if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        if ref_name.is_empty() || ref_name.starts_with('/') || ref_name.contains("..") {
            return None;
        }
        fs::read_to_string(git_dir.join(ref_name))
            .ok()
            .map(|s| s.trim().to_owned())
            .or_else(|| {
                let packed = fs::read_to_string(git_dir.join("packed-refs")).ok()?;
                packed.lines().find_map(|line| {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                        return None;
                    }
                    let mut parts = line.split_whitespace();
                    let sha = parts.next()?;
                    let name = parts.next()?;
                    (name == ref_name).then(|| sha.to_owned())
                })
            })?
    } else {
        head.to_owned()
    };
    if hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hash[..7].to_owned())
    } else {
        None
    }
}
fn build_id() -> String {
    if let Ok(v) = std::env::var("RATKO_BUILD") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Some(v) = option_env!("RATKO_BUILD") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Some(hash) = git_short_hash_in(Path::new(".")) {
        return hash;
    }
    "release".into()
}
fn platform_emoji() -> &'static str {
    if Path::new("/.dockerenv").exists() {
        return "🐳";
    }
    if std::env::var_os("TERMUX_VERSION").is_some() || Path::new("/data/data/com.termux").exists() {
        return "🤖";
    }
    if fs::read_to_string("/proc/version")
        .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
    {
        return "🪟";
    }
    match std::env::consts::OS {
        "linux" => "🐧",
        "macos" => "🍎",
        "windows" => "🪟",
        "android" => "🤖",
        "freebsd" | "openbsd" | "netbsd" => "😈",
        _ => "💻",
    }
}
fn git_status() -> String {
    if !Path::new(".git").exists() {
        return "release".into();
    }
    match Command::new("git")
        .args(["status", "--porcelain"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(out) if out.status.success() => {
            let dirty = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count();
            if dirty == 0 {
                "clean".into()
            } else {
                format!("dirty ({dirty})")
            }
        }
        _ => "unknown".into(),
    }
}
fn format_peer_id(peer: PeerId, me_id: i64) -> String {
    if peer == PeerId::self_user() && me_id != 0 {
        me_id.to_string()
    } else if let Some(id) = peer.bot_api_dialog_id() {
        id.to_string()
    } else {
        peer.to_string()
    }
}
pub(super) const RATKO_BANNER: &str =
    "https://raw.githubusercontent.com/unsidogandon/ratko/main/banner.jpg";
pub(super) fn ratko_rich(s: &Settings) -> String {
    let template = s
        .label("settings.rich_ratko_message", "<h1>Ratko {version}</h1>")
        .replace("Ratko TL", "grammers");
    let status = if template.contains("{git_status}") {
        escape(&git_status())
    } else {
        String::new()
    };
    format_template(
        &template,
        &[
            ("banner_url", RATKO_BANNER.into()),
            ("platform", "☃️".into()),
            ("platform_emoji", platform_emoji().into()),
            ("version", env!("CARGO_PKG_VERSION").into()),
            ("build", escape(&build_id())),
            ("git_status", status),
            ("htl_version", "0.12".into()),
            ("layer", grammers_client::tl::LAYER.to_string()),
            (
                "current_user",
                escape(&std::env::var("USER").unwrap_or_default()),
            ),
        ],
    )
}
pub async fn run(ctx: Context<'_>) -> Reply {
    let elapsed = uptime(ctx.seconds);
    let version = env!("CARGO_PKG_VERSION");
    match ctx.cmd {
        "ubinfo" => {
            return Ok(ctx
                .settings
                .label("heroku_info.desc", "Ratko userbot")
                .into());
        }
        "ratko" | "heroku" => {
            if config::value(ctx.settings, "Settings.rich_mode") == "true" {
                ctx.runtime.rich_response = Some(ratko_rich(ctx.settings));
            }
            let build = escape(&build_id());
            let mut text = ctx
                .settings
                .label("settings.ratko", "{} <b>{}.{}.{}</b>")
                .to_owned();
            for item in [
                "☃️ <b>ratko userbot</b>",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR"),
                env!("CARGO_PKG_VERSION_PATCH"),
                build.as_str(),
            ] {
                text = text.replacen("{}", item, 1);
            }
            let status = if text.contains("{git_status}") {
                escape(&git_status())
            } else {
                String::new()
            };
            return Ok(format_template(
                &text,
                &[
                    ("build", build),
                    ("platform_emoji", platform_emoji().into()),
                    ("git_status", status),
                ],
            ));
        }
        "uptime" => return Ok(elapsed),
        "id" => {
            return Ok(format!(
                "Чат: {}",
                format_peer_id(ctx.msg.peer_id(), ctx.me_id)
            ));
        }
        _ => {}
    }
    let before = cpu();
    let start = Instant::now();
    let me = ctx.client.get_me().await?;
    let ping = format!("{:.3}", start.elapsed().as_secs_f64() * 1000.);
    let owner = format!(
        "<b><a href=\"tg://user?id={}\">{}</a></b>",
        me.id().bare_id_unchecked(),
        escape(&me.full_name())
    );
    let cpu_usage = match (before, cpu()) {
        (Some((a, b)), Some((c, d))) if c > a => format!(
            "{:.1}%",
            100.0 * (1.0 - (d.saturating_sub(b) as f64 / (c - a) as f64)).clamp(0.0, 1.0)
        ),
        _ => "—".into(),
    };
    let cores = std::thread::available_parallelism()
        .map(|v| v.to_string())
        .unwrap_or_else(|_| "—".into());
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let ram = memory(&status, "VmRSS:")
        .map(|kb| format!("{:.1} MB", kb as f64 / 1024.))
        .unwrap_or_else(|| "—".into());
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let swap = match (memory(&mem, "SwapTotal:"), memory(&mem, "SwapFree:")) {
        (Some(total), Some(free)) => format!(
            "{} MB / {} MB",
            total.saturating_sub(free) / 1024,
            total / 1024
        ),
        _ => "—".into(),
    };
    let os = fs::read_to_string("/etc/os-release")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|s| escape(s.trim_matches('"')))
        .unwrap_or_else(|| std::env::consts::OS.into());
    let branch = fs::read_to_string(".git/HEAD")
        .ok()
        .and_then(|s| s.trim().strip_prefix("ref: refs/heads/").map(escape))
        .unwrap_or_else(|| "Rust".into());
    let template = config::value(ctx.settings, "RatkoInfo.custom_message");
    let banner = config::value(ctx.settings, "RatkoInfo.banner_url");
    let configured_ping_emoji = config::value(ctx.settings, "RatkoInfo.ping_emoji");
    let ping_emoji = if configured_ping_emoji.is_empty() {
        "🚀"
    } else {
        configured_ping_emoji
    };
    let rich_base = if template.is_empty() {
        ctx.settings.label("heroku_info.rich_info_message", CLASSIC)
    } else {
        template
    };
    let needs_git_status = template.contains("{git_status}") || rich_base.contains("{git_status}");
    let git_stat = if needs_git_status {
        escape(&git_status())
    } else {
        String::new()
    };
    let values = [
        ("me", owner),
        ("version", format!("<i>{version}</i>")),
        ("build", escape(&build_id())),
        ("uptime", elapsed),
        ("ram_usage", ram),
        ("swap_usage", swap),
        (
            "platform",
            format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH),
        ),
        ("platform_emoji", platform_emoji().into()),
        ("ping", ping),
        ("ping_emoji", ping_emoji.to_owned()),
        ("git_status", git_stat),
        (
            "prefix",
            format!(
                "«<code>{}</code>»",
                escape(&ctx.settings.prefix.to_string())
            ),
        ),
        ("cpu", format!("{cores} core(-s); {cpu_usage} total")),
        ("cpu_usage", cpu_usage),
        ("os", os),
        ("kernel", file("/proc/sys/kernel/osrelease")),
        ("branch", branch),
        ("hostname", file("/proc/sys/kernel/hostname")),
        ("user", escape(&std::env::var("USER").unwrap_or_default())),
        (
            "upd",
            if std::path::Path::new(".ratko/autoupdate").is_file() {
                "Автообновление включено".into()
            } else {
                "Вручную".into()
            },
        ),
        ("python_ver", format!("Ratko {version}")),
        ("htl_ver", "grammers 0.12".into()),
        ("banner_url", escape(banner)),
        (
            "img",
            if banner.is_empty() {
                String::new()
            } else {
                format!("<img src=\"{}\"/>", escape(banner))
            },
        ),
    ];
    let mut rich = rich_base
        .replace("<figure><img src=\"{banner_url}\"/></figure>", "")
        .replace("Python", "Rust");
    if ctx
        .settings
        .options
        .get("RatkoInfo.ping_emoji")
        .is_some_and(|v| !v.is_empty())
    {
        rich = rich.replace(
            "<tg-emoji emoji-id=5931472654660800739>📊</tg-emoji>",
            ping_emoji,
        );
    }
    ctx.runtime.rich_response = Some(format_template(&rich, &values));
    Ok(format_template(
        if template.is_empty() {
            CLASSIC
        } else {
            template
        },
        &values,
    ))
}
#[test]
fn day_boundary() {
    assert_eq!(uptime(86400), "1 day(s), 0:00:00")
}
#[test]
fn placeholders_do_not_expand_values() {
    assert_eq!(
        format_template(
            "{me}: {version}",
            &[("me", "{version}".into()), ("version", "42".into())]
        ),
        "{version}: 42"
    );
}
#[test]
fn git_hash_ping_emoji_and_saved_messages_id() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(git_short_hash_in(dir.path()), None);
    let git = dir.path().join(".git");
    fs::create_dir_all(git.join("refs/heads")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git.join("refs/heads/main"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
    assert_eq!(git_short_hash_in(dir.path()).as_deref(), Some("0123456"));

    fs::remove_file(git.join("refs/heads/main")).unwrap();
    fs::write(
        git.join("packed-refs"),
        "# pack-refs\nfedcba9876543210fedcba9876543210fedcba98 refs/heads/main\n",
    )
    .unwrap();
    assert_eq!(git_short_hash_in(dir.path()).as_deref(), Some("fedcba9"));

    fs::write(
        git.join("HEAD"),
        "abcdef1234567890abcdef1234567890abcdef12\n",
    )
    .unwrap();
    assert_eq!(git_short_hash_in(dir.path()).as_deref(), Some("abcdef1"));

    assert_eq!(format_peer_id(PeerId::self_user(), 123456789), "123456789");
    let rendered = format_template(
        CLASSIC,
        &[("ping_emoji", "⚡".into()), ("ping", "12.3".into())],
    );
    assert!(rendered.contains("⚡12.3"));
}
