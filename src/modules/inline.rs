use super::*;
pub async fn run(ctx: Context<'_>) -> Reply {
    let mut username = ctx.args.trim_start_matches('@').to_ascii_lowercase();
    if ctx.cmd == "ch_bot_token" {
        // Never use a token from a chat or include it in settings and backups.
        username.clear();
    } else if !(5..=32).contains(&username.len())
        || !username.ends_with("bot")
        || !username.as_bytes()[0].is_ascii_alphabetic()
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Ok("🚫 Укажи username бота, заканчивающийся на bot".into());
    }
    ctx.runtime.setup_inline = Some(username);
    Ok("🤖 Включи /setinline у @BotFather. Введи токен и API_HASH в терминале Ratko, не в Telegram.".into())
}
