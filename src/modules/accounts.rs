use super::*;
use std::path::{Path, PathBuf};
pub fn profile(root: &Path, name: &str) -> std::io::Result<PathBuf> {
    if name == "main" {
        return Ok(root.to_owned());
    }
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(std::io::Error::other(
            "Укажи короткое имя профиля: a–z, цифры, _ или -",
        ));
    }
    Ok(root.join(".ratko").join("profiles").join(name))
}
pub async fn run(ctx: Context<'_>) -> Reply {
    let name = ctx.args.trim();
    if name.is_empty() {
        return Ok(format!(
            "Укажи имя профиля: {}{} work. Основной профиль — main. Вход и подтверждение выполняются в терминале.",
            ctx.settings.prefix, ctx.cmd
        ));
    }
    let path = match profile(&ctx.runtime.base, name) {
        Ok(path) => path,
        Err(e) => return Ok(e.to_string()),
    };
    if ctx.cmd == "addacc" {
        if path.exists() {
            return Ok("Профиль уже существует".into());
        }
        std::fs::create_dir_all(&path)?;
    } else if !path.is_dir() {
        return Ok("Профиль не найден".into());
    }
    ctx.runtime.switch_profile = Some(name.to_string());
    Ok(format!(
        "Профиль {name}. Подтверди переключение в терминале."
    ))
}
#[test]
fn isolated_profiles() {
    let root = Path::new("/app");
    assert!(profile(root, "../x").is_err());
    assert!(profile(root, "/tmp").is_err());
    assert_eq!(profile(root, "main").unwrap(), root);
    assert_eq!(
        profile(root, "work").unwrap(),
        root.join(".ratko/profiles/work")
    );
}
