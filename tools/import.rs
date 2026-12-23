//! Import static strings and a command inventory from an upstream Ratko checkout.
//! No upstream code is executed.
use std::{collections::BTreeSet, env, fs, path::PathBuf};
fn main() -> std::io::Result<()> {
    let root = PathBuf::from(env::args().nth(1).expect("path to upstream checkout")).join("heroku");
    let mut catalog = BTreeSet::new();
    for file in fs::read_dir(root.join("langpacks"))? {
        let path = file?.path();
        if path.extension().is_none_or(|s| s != "yml") {
            continue;
        }
        let lang = path.file_stem().unwrap().to_string_lossy();
        let data = fs::read_to_string(&path)?;
        let mut section = "";
        for line in data.lines() {
            if !line.starts_with(' ') && line.ends_with(':') {
                section = line.trim_end_matches(':');
                continue;
            }
            let Some((key, value)) = line.strip_prefix("  ").and_then(|s| s.split_once(": "))
            else {
                continue;
            };
            if key.starts_with("_cmd_doc_")
                || matches!(
                    (section, key),
                    (
                        "help",
                        "all_header"
                            | "no_mod"
                            | "hidden_shown"
                            | "offchats"
                            | "rich_core"
                            | "rich_modules"
                            | "rich_commands"
                            | "rich_placeholders"
                            | "core_notice"
                            | "not_exact"
                    ) | (
                        "translations",
                        "lang_saved"
                            | "incorrect_language"
                            | "pack_saved"
                            | "choose_language"
                            | "off_langs"
                            | "meme_langs"
                            | "downloaded_langs"
                            | "btn_back"
                            | "btn_yes"
                            | "btn_cancel"
                            | "btn_delete"
                            | "no_downloaded"
                            | "choose_downloaded"
                            | "confirm_lang"
                            | "action_cancelled"
                            | "lang_deleted"
                            | "check_pack"
                            | "check_url"
                            | "not_official"
                    ) | ("quickstart", "language")
                        | (
                            "translate",
                            "no_args" | "translated_text" | "language" | "error"
                        )
                        | (
                            "heroku_info",
                            "desc" | "rich_info_message" | "up-to-date" | "non_detectable"
                        )
                        | (
                            "updater",
                            "restarting_caption"
                                | "success"
                                | "full_success"
                                | "full_fail"
                                | "secure_boot_complete"
                                | "secure_boot_fail"
                                | "btn_restart"
                                | "restart_confirm"
                                | "secure_boot_confirm"
                                | "cancel"
                        )
                        | (
                            "heroku_settings",
                            "inline_settings"
                                | "watchers"
                                | "enabled"
                                | "disabled"
                                | "mod404"
                                | "args"
                                | "confirm_restart"
                                | "confirm_update"
                                | "suggest_subscribe"
                                | "do_not_suggest_subscribe"
                                | "user_nn"
                                | "cmd_nn"
                                | "no_cmd"
                                | "cmd404"
                                | "private_not_allowed"
                                | "reply_required"
                                | "user_nn_list"
                                | "chat_nn_list"
                                | "cmd_nn_list"
                                | "close_menu"
                                | "btn_restart"
                                | "btn_update"
                                | "nothing"
                        )
                        | (
                            "heroku_config",
                            "choose_core"
                                | "configure"
                                | "configuring_mod"
                                | "builtin"
                                | "external"
                                | "back_btn"
                                | "close_btn"
                                | "set_default_btn"
                                | "enter_value_btn"
                                | "no_option"
                                | "option_saved"
                                | "option_reset"
                                | "configuring_option"
                                | "typehint"
                                | "validation_error"
                        )
                        | (
                            "heroku_backup",
                            "invalid_args"
                                | "period"
                                | "never_bot"
                                | "saved_bot"
                                | "saved"
                                | "never"
                                | "backup_caption"
                                | "backupall_info"
                                | "modules_backup"
                                | "reply_to_file"
                        )
                        | ("heroku_config", "set")
                        | (
                            "test",
                            "logs_cleared"
                                | "suspended"
                                | "suspend_invalid_time"
                                | "no_logs"
                                | "choose_loglevel"
                                | "set_loglevel"
                                | "logs_caption"
                                | "confidential"
                                | "confidential_text"
                                | "send_anyway"
                                | "cancel"
                                | "back"
                        )
                        | (
                            "heroku_security",
                            "created_sgroup"
                                | "deleted_sgroup"
                                | "invalid_name"
                                | "li"
                                | "no_args"
                                | "no_command"
                                | "no_owner"
                                | "no_permissions"
                                | "no_rule"
                                | "no_rules"
                                | "no_target"
                                | "no_user"
                                | "no_users"
                                | "not_a_user"
                                | "owner_added"
                                | "owner_exists"
                                | "owner_list"
                                | "owner_prefix"
                                | "owner_prefix_invalid"
                                | "owner_removed"
                                | "owner_target"
                                | "owneradd_usage"
                                | "permissions"
                                | "permissions_list"
                                | "rules"
                                | "self"
                                | "sgroup_already_exists"
                                | "sgroup_info"
                                | "sgroup_li"
                                | "sgroup_not_found"
                                | "sgroups_list"
                                | "user_added_to_sgroup"
                                | "user_already_in_sgroup"
                                | "user_not_in_sgroup"
                                | "user_removed_from_sgroup"
                                | "users_list"
                                | "warning"
                                | "what"
                        )
                        | (
                            "settings",
                            "aliases"
                                | "blacklisted"
                                | "unblacklisted"
                                | "user_blacklisted"
                                | "user_unblacklisted"
                                | "who_to_blacklist"
                                | "who_to_unblacklist"
                                | "too_many_args"
                                | "what_prefix"
                                | "prefix_incorrect"
                                | "prefix_set"
                                | "entity_prefix_set"
                                | "invalid_id_or_username"
                                | "not_a_user"
                                | "id_not_found_scgroup"
                                | "ratko"
                                | "rich_ratko_message"
                                | "db_cleared"
                                | "aliases_cleared"
                                | "alias_created"
                                | "aliases_created"
                                | "aliases_created_line"
                                | "alias_removed"
                                | "aliases_removed"
                                | "alias_exists"
                                | "alias_args"
                                | "delalias_args"
                                | "no_alias"
                                | "no_command"
                                | "confirm_cleardb"
                                | "cleardb_confirm"
                                | "cancel"
                        )
                )
            {
                let key = if key.starts_with("_cmd_doc_") {
                    format!("doc.{}", &key[9..])
                } else {
                    format!("{section}.{key}")
                };
                catalog.insert(format!("{lang}\t{key}\t{}", value.trim()));
            }
        }
    }
    fs::write(
        "src/modules/labels.tsv",
        catalog.into_iter().collect::<Vec<_>>().join("\n"),
    )?;
    let mut inventory = BTreeSet::new();
    for file in fs::read_dir(root.join("modules"))? {
        let path = file?.path();
        if path.extension().is_none_or(|s| s != "py") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy();
        let mut command = false;
        for line in fs::read_to_string(&path)?.lines() {
            if line.starts_with("    @loader.command") {
                command = true
            }
            if command && let Some((_, alias)) = line.split_once("alias=\"") {
                inventory.insert(format!("{name}\t{}", alias.split('"').next().unwrap()));
            }
            if let Some((method, _)) = line
                .strip_prefix("    async def ")
                .and_then(|s| s.split_once('('))
            {
                if command || method.ends_with("cmd") {
                    inventory.insert(format!(
                        "{name}\t{}",
                        method.strip_suffix("cmd").unwrap_or(method)
                    ));
                }
                command = false;
            }
        }
    }
    fs::write(
        "src/modules/upstream.tsv",
        inventory.into_iter().collect::<Vec<_>>().join("\n"),
    )
}
