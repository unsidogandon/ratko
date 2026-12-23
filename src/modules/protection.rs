use super::*;
pub(super) fn toggle(s: &mut Settings) -> Reply {
    let mut next = s.clone();
    next.ui.protection = !next.ui.protection;
    s.replace(next)?;
    Ok(format!(
        "<tg-emoji emoji-id=5458450833857322148>👌</tg-emoji> <b>Защита {}</b>",
        if s.ui.protection {
            "включена"
        } else {
            "отключена"
        }
    ))
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "api_fw_protection" {
        if ctx.args == "confirm" {
            return toggle(ctx.settings);
        }
        if ctx.runtime.bot.is_some() {
            return config::open(&ctx, ctx.cmd).await;
        }
        return Ok(format!(
            "⚠️ <b>Ты уверен?</b>\n<code>{}api_fw_protection confirm</code>",
            crate::rich::escape(&ctx.settings.prefix.to_string())
        ));
    }
    let Ok(seconds) = ctx.args.parse::<u32>() else {
        return Ok("🚫 <b>Неверные аргументы</b>".into());
    };
    ctx.runtime.unprotected_until =
        std::time::Instant::now().checked_add(std::time::Duration::from_secs(seconds.into()));
    Ok(format!(
        "<tg-emoji emoji-id=5458450833857322148>👌</tg-emoji> <b>Защита API отключена на {seconds} секунд</b>"
    ))
}
