use super::*;
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "suspend" {
        let Some(t) = ctx
            .args
            .parse::<f64>()
            .ok()
            .filter(|v| (0.0..=3153600000.).contains(v))
        else {
            return Ok(ctx
                .settings
                .label("test.suspend_invalid_time", "🚫 Неверное время заморозки")
                .into());
        };
        ctx.runtime.suspended_until =
            std::time::Instant::now().checked_add(std::time::Duration::from_secs_f64(t));
        return Ok(ctx
            .settings
            .label("test.suspended", "🥶 {}")
            .replace("{}", &format!("{t:?}")));
    }
    if ctx.cmd == "version" {
        return Ok(format!("Ratko Rust {}", env!("CARGO_PKG_VERSION")));
    }
    let now = std::time::Instant::now();
    let emoji = crate::rich::render(config::value(ctx.settings, "Tester.ping_emoji"));
    let message = if ctx.msg.outgoing() {
        ctx.msg.edit(emoji).await?;
        None
    } else {
        Some(ctx.msg.reply(emoji).await?)
    };
    let ping = now.elapsed().as_secs_f64() * 1000.;
    let uptime = info::uptime(ctx.seconds);
    let template = config::value(ctx.settings, "Tester.custom_message");
    let mut roll = [0u8];
    let hint =
        if template.contains("{ping_hint}") && getrandom::fill(&mut roll).is_ok() && roll[0] < 85 {
            config::value(ctx.settings, "Tester.hint")
        } else {
            ""
        };
    let mut fields = [
        ("ping", format!("{:?}", (ping * 1000.).round() / 1000.)),
        ("uptime", uptime),
        ("ping_hint", hint.to_string()),
        (
            "platform",
            format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH),
        ),
        (
            "hostname",
            if template.contains("{hostname}") {
                info::file("/proc/sys/kernel/hostname")
            } else {
                String::new()
            },
        ),
        (
            "user",
            crate::rich::escape(&std::env::var("USER").unwrap_or_default()),
        ),
        ("img", String::new()),
    ];
    let response = info::format_template(template, &fields);
    let url = config::value(ctx.settings, "Tester.banner_url");
    if message.is_none() && config::value(ctx.settings, "Tester.rich_mode") == "true" {
        if !url.is_empty() {
            fields.last_mut().unwrap().1 = format!(
                "<img src=\"{}\"/>",
                crate::rich::escape(url).replace('"', "&quot;")
            );
        }
        ctx.runtime.rich_response = Some(
            info::format_template(template, &fields)
                .replace("\r\n", "<br>")
                .replace('\n', "<br>"),
        );
    }
    if let Some(message) = message {
        message.edit(crate::rich::render(&response)).await?;
        return Ok(String::new());
    }
    Ok(response)
}
