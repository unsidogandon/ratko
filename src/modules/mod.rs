use crate::commands::Settings;
pub(crate) use config::verify_buttons;
use grammers_client::{Client, message::Message};

pub struct Context<'a> {
    pub runtime: &'a mut crate::runtime::Runtime,
    pub client: &'a Client,
    pub msg: &'a Message,
    pub settings: &'a mut Settings,
    pub cmd: &'a str,
    pub args: &'a str,
    pub seconds: u64,
    pub me_id: i64,
    pub owner_name: &'a str,
    pub links: bool,
}
type Reply = Result<String, Box<dyn std::error::Error>>;

macro_rules! registry {
    ($($module:ident => [$($name:literal),+]),+ $(,)?)=>{
        $(mod $module;)+
        pub(crate) const MODULES:&[(&str,&[&str])]=&[$((stringify!($module),&[$($name),+])),+];
        pub async fn dispatch(mut ctx:Context<'_>)->Reply{
            match ctx.cmd{
                $($($name)|+ => {
                    if ctx.cmd!="unblacklist"&&ctx.settings.module_blocked(&ctx.msg.peer_id().to_string(),stringify!($module)){return Ok(String::new())}
                    if !required(stringify!($module)) && ctx.settings.disabled.contains(stringify!($module)){
                        return Ok(format!("Модуль отключён: {}",stringify!($module)))
                    }
                    $module::run(ctx).await
                }),+
                _=>{
                    let (id, abi, is_grid) = {
                        let (id, module) = ctx.runtime.plugins.find(ctx.cmd).ok_or("Нет команды")?;
                        (
                            id.clone(),
                            module.info.abi,
                            module.info.game.as_deref() == Some("grid3"),
                        )
                    };
                    if ctx.settings.module_blocked(&ctx.msg.peer_id().to_string(), &id) {
                        return Ok(String::new());
                    }
                    if ctx.settings.disabled.contains(&id) {
                        return Ok(format!("Модуль отключён: {id}"));
                    }
                    if is_grid && ctx.runtime.bot.is_some() {
                        let ai = ctx.cmd.ends_with("ai");
                        return config::open_game(&mut ctx, id, ai).await;
                    }
                    if abi >= 2 {
                        let peer = ctx
                            .msg
                            .peer_ref()
                            .await
                            .map_err(|e| e.to_string())?
                            .ok_or("Чат недоступен")?;
                        let reply = ctx
                            .msg
                            .get_reply()
                            .await?
                            .map(crate::plugin_host::make_reply_info);
                        let db_dir = ctx.runtime.plugins.db_dir();
                        let lang = ctx
                            .settings
                            .ui
                            .languages
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "ru".into());
                        let out = ctx.runtime.plugins.items[&id]
                            .call_live(
                                &id,
                                db_dir,
                                ctx.client.clone(),
                                ctx.msg.clone(),
                                peer,
                                reply.clone(),
                                ctx.cmd,
                                ctx.args,
                                ctx.me_id,
                                &lang,
                                ctx.links,
                                &ctx.settings.options,
                                None,
                            )
                            .await?;
                        if !out.dirty_options.is_empty() {
                            let mut next = ctx.settings.clone();
                            next.options.extend(out.dirty_options);
                            ctx.settings.replace(next)?;
                        }
                        if out.open_config {
                            let name=ctx.runtime.plugins.items[&id].info.name.clone();
                            return config::open(&ctx,&name).await;
                        }
                        if let Some(form) = out.inline.form {
                            return config::open_form(&mut ctx, id, form, reply, peer).await;
                        }
                        if let Some((pages, prev, next_lbl, close)) = out.pager {
                            if ctx.runtime.bot.is_some() {
                                return config::open_pager(&mut ctx, pages, prev, next_lbl, close).await;
                            }
                            return Ok(pages.into_iter().next().unwrap_or_default());
                        }
                        if out.answered {
                            return Ok(String::new());
                        }
                        return Ok(out.text);
                    }
                    ctx.runtime.plugins.items[&id].call(ctx.cmd, ctx.args, &ctx.settings.options)
                }
            }
        }
    }
}
registry! {
    help=>["help","helphide","modules","support"],
    loader=>["enable","disable","loadmod","lm","unloadmod","ulm","dlmod","dlm","ml","clearmodules","addrepo","delrepo","repos","dlmall"],
    protection=>["api_fw_protection","suspend_api_protect"],
    translations=>["setlang","dllangpack"],
    interface=>["settings","nonickuser","nonickchat","nonickcmd","nonickusers","nonickchats","nonickcmds","installation","watchers","watcher","watcherbl"],
    settings=>["setprefix","aliases","addalias","delalias","blacklist","unblacklist","cleardb","clearmodule"],
    config=>["config","cfg","fconfig","fcfg"],
    info=>["info","ratko","heroku","uptime","id","ubinfo"],
    diagnostics=>["ping","version","suspend"],
    backup=>["backupdb","restoredb","backupmods","restoremods","backupall","restoreall","set_backup_period"],
    translate=>["tr"],
    shakal=>["shakal","шакал","ffmpeg"],
    logs=>["logs","clearlogs"],
    control=>["restart","limits","ubstop","changelog","source","update","rollback","autoupdate"],
    accounts=>["addacc","switchacc"],
    inline=>["ch_bot_token","ch_ratko_bot","ch_heroku_bot"],
    security=>["security","sgroups","sgroup","newsgroup","delsgroup","sgroupadd","sgroupdel","tsec","tsecrm","tsecclr","blacklistuser","unblacklistuser","ownerlist","owneradd","ownerrm","querysec","inlinesec"],
}
fn required(name: &str) -> bool {
    matches!(name, "loader" | "settings" | "help" | "config" | "security")
}
pub use accounts::profile;
pub use backup::scheduled_backup;
pub use config::Companion;
pub(crate) use config::LogApi;
pub use config::{deliver, verify_inline};
pub use control::check_update;
pub(crate) use interface::dispatch_event;
pub use interface::watch;
pub use interface::{Filter, Preferences};
pub use security::Access;
pub fn reserved(name: &str) -> bool {
    help::lookup(name).is_some()
}
pub fn known(name: &str) -> bool {
    MODULES.iter().any(|(_, cmds)| cmds.contains(&name))
}

#[test]
fn upstream_inventory() {
    let names = include_str!("upstream.tsv")
        .lines()
        .map(|row| row.split_once('\t').unwrap().1)
        .collect::<Vec<_>>();
    let missing = names
        .iter()
        .filter(|name| !known(name))
        .copied()
        .collect::<Vec<_>>();
    println!(
        "Registered upstream names: {}/{}. Missing: {}",
        names.len() - missing.len(),
        names.len(),
        missing.join(", ")
    );
    assert!(
        names.len() - missing.len() >= 89,
        "regression in command coverage"
    );
}

#[test]
fn unique_commands() {
    let mut names = std::collections::BTreeSet::new();
    for (_, commands) in MODULES {
        for command in *commands {
            assert!(names.insert(command));
        }
    }
}
