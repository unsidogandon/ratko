use super::*;
use crate::rich::escape;
use grammers_client::peer::Peer;
use grammers_session::types::PeerId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const EMOJI_BAN: &str = "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji>";
const EMOJI_OWNER: &str = "<tg-emoji emoji-id=5386399931378440814>😎</tg-emoji>";
const EMOJI_KEY: &str = "<tg-emoji emoji-id=5472308992514464048>🔐</tg-emoji>";
const EMOJI_LOCK: &str = "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji>";
const EMOJI_BULLET: &str = "<tg-emoji emoji-id=4974307891025543730>▫️</tg-emoji>";
const EMOJI_CHAT_RULE: &str = "<tg-emoji emoji-id=6037355667365300960>👥</tg-emoji>";
const EMOJI_USER_RULE: &str = "<tg-emoji emoji-id=6037122016849432064>👤</tg-emoji>";
const EMOJI_INFO: &str = "<tg-emoji emoji-id=5870609858520158157>ℹ</tg-emoji>";

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Access {
    operators: BTreeSet<i64>,
    pub inline: bool,
    pub inline_commands: BTreeSet<String>,
    groups: BTreeMap<String, BTreeSet<i64>>,
    blocked: BTreeSet<i64>,
    rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    names: BTreeMap<i64, String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
enum Target {
    User(i64),
    Chat(i64),
    Group(String),
}

#[derive(Clone, Serialize, Deserialize)]
struct Rule {
    target: Target,
    command: String,
    expires: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    entity_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    entity_url: String,
}

impl Rule {
    fn is_active(&self, ts: u64) -> bool {
        self.expires == 0 || self.expires > ts
    }
}

enum RuleFilter {
    All,
    Users,
    Chats,
    Groups,
    Exact(Target),
    Command(String),
}

impl RuleFilter {
    fn matches(&self, rule: &Rule) -> bool {
        match self {
            Self::All => true,
            Self::Users => matches!(rule.target, Target::User(_)),
            Self::Chats => matches!(rule.target, Target::Chat(_)),
            Self::Groups => matches!(rule.target, Target::Group(_)),
            Self::Exact(target) => &rule.target == target,
            Self::Command(cmd) => rule.command == *cmd,
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fmt_pos(template: &str, values: &[&str]) -> String {
    let mut parts = template.split("{}");
    let mut out = parts.next().unwrap_or_default().to_string();
    let mut vals = values.iter();
    for part in parts {
        if let Some(val) = vals.next() {
            out.push_str(val);
        }
        out.push_str(part);
    }
    out
}

fn duration(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty()
        || s.eq_ignore_ascii_case("forever")
        || s.eq_ignore_ascii_case("permanent")
        || s.eq_ignore_ascii_case("perm")
        || s.to_lowercase() == "навсегда"
    {
        return Some(0);
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<u64>().ok().filter(|v| *v > 0);
    }
    let mut total = 0u64;
    let mut rest = s;
    while !rest.is_empty() {
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 || digits_len == rest.len() {
            return None;
        }
        let amount = rest[..digits_len].parse::<u64>().ok()?;
        if amount == 0 {
            return None;
        }
        let unit = rest.as_bytes()[digits_len].to_ascii_lowercase();
        let multiplier = match unit {
            b's' => 1u64,
            b'm' => 60,
            b'h' => 3_600,
            b'd' => 86_400,
            b'w' => 604_800,
            _ => return None,
        };
        let part = amount.checked_mul(multiplier)?;
        total = total.checked_add(part)?;
        rest = &rest[digits_len + 1..];
    }
    (total > 0).then_some(total)
}

fn plural_ru(n: u64, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    let mod100 = n % 100;
    let mod10 = n % 10;
    if (11..=14).contains(&mod100) {
        many
    } else if mod10 == 1 {
        one
    } else if (2..=4).contains(&mod10) {
        few
    } else {
        many
    }
}

fn format_duration_parts(seconds: u64, accusative: bool) -> String {
    if seconds == 0 {
        return "навсегда".into();
    }
    let units: [(u64, &str, &str, &str); 5] = if accusative {
        [
            (604_800, "неделю", "недели", "недель"),
            (86_400, "день", "дня", "дней"),
            (3_600, "час", "часа", "часов"),
            (60, "минуту", "минуты", "минут"),
            (1, "секунду", "секунды", "секунд"),
        ]
    } else {
        [
            (604_800, "неделя", "недели", "недель"),
            (86_400, "день", "дня", "дней"),
            (3_600, "час", "часа", "часов"),
            (60, "минута", "минуты", "минут"),
            (1, "секунда", "секунды", "секунд"),
        ]
    };
    let mut rem = seconds;
    let mut parts = Vec::new();
    for (unit_secs, one, few, many) in units {
        if rem >= unit_secs {
            let count = rem / unit_secs;
            rem %= unit_secs;
            parts.push(format!("{count} {}", plural_ru(count, one, few, many)));
            if parts.len() == 2 {
                break;
            }
        }
    }
    parts.join(" ")
}

fn format_duration(seconds: u64) -> String {
    format_duration_parts(seconds, false)
}

fn format_duration_for(seconds: u64) -> String {
    if seconds == 0 {
        "навсегда".into()
    } else {
        format!("на {}", format_duration_parts(seconds, true))
    }
}

fn shareable(command: &str, s: &Settings) -> bool {
    matches!(command, "ping" | "uptime" | "version" | "id") || s.external.contains(command)
}

fn normalize_command(raw: &str, s: &Settings) -> String {
    let trimmed = raw.trim();
    let stripped = s
        .strip_prefix(trimmed, None)
        .unwrap_or_else(|| trimmed.trim_start_matches(s.prefix.as_str()));
    stripped.trim_start_matches('@').to_lowercase()
}

fn valid_group_name(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 64 && raw.chars().all(char::is_alphanumeric)
}

fn is_explicit_target_token(raw: &str) -> bool {
    (raw.starts_with('@') && raw.len() > 1) || raw.parse::<i64>().is_ok()
}

fn safe_url(url: &str) -> Option<&str> {
    if let Some(id) = url.strip_prefix("tg://user?id=") {
        if id.parse::<i64>().is_ok_and(|v| v > 0) {
            return Some(url);
        }
    } else if let Some(username) = url.strip_prefix("https://t.me/") {
        if !username.is_empty()
            && username.len() <= 32
            && username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Some(url);
        }
    }
    None
}

fn target_sort_key(target: &Target) -> (u8, i64, &str) {
    match target {
        Target::Chat(id) => (0, *id, ""),
        Target::User(id) => (1, *id, ""),
        Target::Group(name) => (2, 0, name.as_str()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UserToken<'a> {
    Empty,
    UserId(i64),
    NonUserId(i64),
    Username(&'a str),
    Invalid,
}

fn parse_user_token(raw: &str) -> UserToken<'_> {
    let raw = raw.trim();
    if raw.is_empty() {
        return UserToken::Empty;
    }
    if let Ok(id) = raw.parse::<i64>() {
        return if id > 0 {
            UserToken::UserId(id)
        } else {
            UserToken::NonUserId(id)
        };
    }
    let name = raw.strip_prefix('@').unwrap_or(raw);
    if !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        UserToken::Username(name)
    } else {
        UserToken::Invalid
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OwnerAddArgs<'a> {
    force: bool,
    nonick: bool,
    prefixes: Vec<&'a str>,
    target: Option<&'a str>,
}

fn parse_owneradd_args(raw: &str) -> Result<OwnerAddArgs<'_>, ()> {
    let mut force = false;
    let mut nonick = false;
    let mut prefixes = Vec::new();
    let mut target = None;
    let mut tokens = raw.split_whitespace();
    while let Some(arg) = tokens.next() {
        match arg {
            "-f" | "--force" => force = true,
            "-n" | "--nonick" => nonick = true,
            "-p" | "--prefix" => {
                let Some(val) = tokens.next() else {
                    return Err(());
                };
                if matches!(
                    val,
                    "-f" | "--force" | "-n" | "--nonick" | "-p" | "--prefix"
                ) {
                    return Err(());
                }
                if !prefixes.contains(&val) {
                    prefixes.push(val);
                }
            }
            _ => {
                if target.is_some() {
                    return Err(());
                }
                target = Some(arg);
            }
        }
    }
    Ok(OwnerAddArgs {
        force,
        nonick,
        prefixes,
        target,
    })
}

fn validate_prefixes(prefixes: &[&str], allow_long: bool) -> bool {
    prefixes.iter().all(|p| {
        !p.is_empty()
            && *p != "s"
            && !p.contains(char::is_control)
            && !p.contains(char::is_whitespace)
            && (allow_long || p.chars().count() == 1)
    })
}

fn sgroup_not_found(s: &Settings, name: &str) -> String {
    fmt_pos(
        s.label(
            "heroku_security.sgroup_not_found",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Группа безопасности</b> <code>{}</code> <b>не найдена</b>",
        ),
        &[&escape(name)],
    )
}

fn no_command_msg(s: &Settings, cmd: &str) -> String {
    fmt_pos(
        s.label(
            "heroku_security.no_command",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Команда</b> <code>{}</code> <b>не найдена!</b>",
        ),
        &[&escape(cmd)],
    )
}

fn add_nonick_user(ui: &mut Preferences, user_id: i64) {
    if let Ok(mut value) = serde_json::to_value(&*ui)
        && let Some(obj) = value.as_object_mut()
    {
        let id_str = user_id.to_string();
        let entry = obj
            .entry("users")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let Some(arr) = entry.as_array_mut()
            && !arr.iter().any(|v| v.as_str() == Some(id_str.as_str()))
        {
            arr.push(serde_json::Value::String(id_str));
        }
        if let Ok(updated) = serde_json::from_value(value) {
            *ui = updated;
        }
    }
}

fn owneradd_confirm_cmd(prefix: &str, parsed: &OwnerAddArgs<'_>, id: i64) -> String {
    let mut confirm = format!("{prefix}owneradd -f");
    if parsed.nonick {
        confirm.push_str(" -n");
    }
    for p in &parsed.prefixes {
        confirm.push_str(" -p ");
        confirm.push_str(p);
    }
    confirm.push(' ');
    confirm.push_str(&id.to_string());
    confirm
}

fn prune_prefix_if_unused(next: &mut Settings, user_id: i64) {
    if !next.access.has_personal_access(user_id) {
        next.personal_prefixes.remove(&user_id);
    }
}

impl Access {
    pub(super) fn has_personal_access(&self, user: i64) -> bool {
        self.operators.contains(&user)
            || self.groups.values().any(|g| g.contains(&user))
            || self
                .rules
                .iter()
                .any(|r| r.target == Target::User(user) && (r.expires == 0 || r.expires > now()))
    }
    pub fn direct(&self, user: i64, cmd: &str) -> bool {
        self.rules.iter().any(|r| {
            r.target == Target::User(user)
                && r.command == cmd
                && (r.expires == 0 || r.expires > now())
        })
    }
    pub fn empty(&self) -> bool {
        self.rules.is_empty() && self.operators.is_empty()
    }
    pub fn inline_allowed(&self, id: i64, cmd: &str) -> bool {
        self.inline
            && self.operators.contains(&id)
            && !self.blocked.contains(&id)
            && self.inline_commands.contains(cmd)
    }
    pub fn allowed(&self, user: i64, chat: i64, cmd: &str, s: &Settings) -> bool {
        !self.blocked.contains(&user)
            && shareable(cmd, s)
            && (self.operators.contains(&user)
                || self.rules.iter().any(|r| {
                    r.command == cmd
                        && (r.expires == 0 || r.expires > now())
                        && match &r.target {
                            Target::User(id) => *id == user,
                            Target::Chat(id) => *id == chat,
                            Target::Group(name) => {
                                self.groups.get(name).is_some_and(|g| g.contains(&user))
                            }
                        }
                }))
    }

    fn remember(&mut self, id: i64, name: &str) {
        let name = name.trim();
        if !name.is_empty() && name != id.to_string() {
            if self.names.len() >= 512 && !self.names.contains_key(&id) {
                self.names.pop_first();
            }
            self.names.insert(id, name.to_owned());
        }
    }

    fn display_name(&self, id: i64, preferred: Option<&str>) -> String {
        if let Some(name) = preferred.map(str::trim).filter(|n| !n.is_empty()) {
            return name.to_owned();
        }
        if let Some(name) = self.names.get(&id).filter(|n| !n.is_empty()) {
            return name.clone();
        }
        id.to_string()
    }

    fn prune_expired(&mut self, ts: u64) {
        self.rules.retain(|r| r.is_active(ts));
    }

    fn format_rule_line(&self, rule: &Rule, ts: u64) -> Option<String> {
        if !rule.is_active(ts) {
            return None;
        }
        let time_str = if rule.expires == 0 {
            "навсегда".to_string()
        } else {
            format_duration(rule.expires.saturating_sub(ts))
        };
        let cmd = escape(&rule.command);
        let line = match &rule.target {
            Target::Chat(id) => {
                let label = escape(&self.display_name(
                    *id,
                    (!rule.entity_name.is_empty()).then_some(rule.entity_name.as_str()),
                ));
                if let Some(url) = safe_url(&rule.entity_url) {
                    format!(
                        "{EMOJI_CHAT_RULE} <b><a href=\"{url}\">{label}</a> {time_str} на команду</b> <code>{cmd}</code>"
                    )
                } else {
                    format!(
                        "{EMOJI_CHAT_RULE} <code>{label}</code> <b>{time_str} на команду</b> <code>{cmd}</code>"
                    )
                }
            }
            Target::User(id) => {
                let label = escape(&self.display_name(
                    *id,
                    (!rule.entity_name.is_empty()).then_some(rule.entity_name.as_str()),
                ));
                let fallback_url = format!("tg://user?id={id}");
                let url = safe_url(&rule.entity_url).unwrap_or(&fallback_url);
                format!(
                    "{EMOJI_USER_RULE} <b><a href=\"{url}\">{label}</a> {time_str} на команду</b> <code>{cmd}</code>"
                )
            }
            Target::Group(name) => {
                format!(
                    "{EMOJI_LOCK} <code>{}</code> <b>{time_str} на команду</b> <code>{cmd}</code>",
                    escape(name)
                )
            }
        };
        Some(line)
    }

    fn collect_rule_lines(&self, filter: &RuleFilter, ts: u64) -> Vec<String> {
        let mut matched: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.is_active(ts) && filter.matches(r))
            .collect();
        matched.sort_by(|a, b| {
            target_sort_key(&a.target)
                .cmp(&target_sort_key(&b.target))
                .then_with(|| a.command.cmp(&b.command))
        });
        matched
            .into_iter()
            .filter_map(|r| self.format_rule_line(r, ts))
            .collect()
    }

    fn format_rules_at(&self, filter: &RuleFilter, ts: u64, s: &Settings) -> String {
        let lines = self.collect_rule_lines(filter, ts);
        if lines.is_empty() {
            return s
                .label(
                    "heroku_security.no_rules",
                    "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Нет таргетированных правил безопасности</b>",
                )
                .into();
        }
        fmt_pos(
            s.label(
                "heroku_security.rules",
                "<tg-emoji emoji-id=5472308992514464048>🔐</tg-emoji> <b>Таргетированные правила безопасности:</b>\n\n<blockquote expandable>{}</blockquote>",
            ),
            &[&lines.join("\n")],
        )
    }

    fn format_security_at(&self, cmd: &str, ts: u64, s: &Settings) -> String {
        let prefix = escape(&s.prefix);
        if !cmd.is_empty() {
            if !known(cmd) && !s.external.contains(cmd) {
                return no_command_msg(s, cmd);
            }
            let header = fmt_pos(
                s.label(
                    "heroku_security.permissions",
                    "🔐 <b>Здесь можно настроить разрешения для команды</b> <code>{}{}</code>",
                ),
                &[&prefix, &escape(cmd)],
            );
            if !shareable(cmd, s) {
                return format!(
                    "{header}\n\n{EMOJI_LOCK} <b>Только владелец</b> <i>(системная команда)</i>"
                );
            }
            let mut body = vec![format!(
                "{EMOJI_OWNER} <b>Операторы:</b> <code>{}</code>",
                self.operators.len()
            )];
            if s.external.contains(cmd) {
                let inline_on = self.inline && self.inline_commands.contains(cmd);
                body.push(format!(
                    "<b>Inline:</b> {}",
                    if inline_on { "✅" } else { "🚫" }
                ));
            }
            let lines = self.collect_rule_lines(&RuleFilter::Command(cmd.to_owned()), ts);
            if lines.is_empty() {
                body.push(format!("{EMOJI_LOCK} <i>Таргетированных правил нет</i>"));
            } else {
                body.push(format!(
                    "<b>Таргетированные правила:</b>\n<blockquote expandable>{}</blockquote>",
                    lines.join("\n")
                ));
            }
            return format!("{header}\n\n{}", body.join("\n"));
        }

        let lines = self.collect_rule_lines(&RuleFilter::All, ts);
        let summary = format!(
            "{EMOJI_KEY} <b>Настройки безопасности</b>\n\n\
             {EMOJI_OWNER} <b>Операторы:</b> <code>{}</code>\n\
             {EMOJI_LOCK} <b>Группы безопасности:</b> <code>{}</code>\n\
             {EMOJI_BAN} <b>Чёрный список:</b> <code>{}</code>\n\
             <b>Inline-запросы:</b> {} (<code>{}</code>)",
            self.operators.len(),
            self.groups.len(),
            self.blocked.len(),
            if self.inline { "✅" } else { "❌" },
            self.inline_commands.len(),
        );
        if !lines.is_empty() {
            format!(
                "{summary}\n\n<b>Таргетированные правила:</b>\n<blockquote expandable>{}</blockquote>",
                lines.join("\n")
            )
        } else if self.operators.is_empty() {
            format!("{summary}\n\n{EMOJI_LOCK} <b>Только владелец</b>")
        } else {
            format!("{summary}\n\n{EMOJI_BAN} <i>Таргетированных правил нет</i>")
        }
    }

    fn format_sgroups_at(&self, ts: u64, s: &Settings) -> String {
        if self.groups.is_empty() {
            return format!(
                "{EMOJI_LOCK} <b>Группы безопасности:</b>\n\n<i>Нет групп безопасности</i>"
            );
        }
        let li = s.label(
            "heroku_security.sgroup_li",
            "<tg-emoji emoji-id=4974264756668990388>▫️</tg-emoji> <code>{}</code> · <b>{} пользовател(-ей)</b> · <b>{} правил(-о)</b>",
        );
        let rows = self
            .groups
            .iter()
            .map(|(name, users)| {
                let perms = self
                    .rules
                    .iter()
                    .filter(|r| {
                        r.is_active(ts) && matches!(&r.target, Target::Group(g) if g == name)
                    })
                    .count();
                let u_cnt = users.len().to_string();
                let p_cnt = perms.to_string();
                fmt_pos(li, &[&escape(name), &u_cnt, &p_cnt])
            })
            .collect::<Vec<_>>()
            .join("\n");
        fmt_pos(
            s.label(
                "heroku_security.sgroups_list",
                "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Группы безопасности:</b>\n\n{}",
            ),
            &[&rows],
        )
    }

    fn format_sgroup_at(&self, name: &str, ts: u64, s: &Settings) -> Option<String> {
        let group = self.groups.get(name)?;
        let li = s.label(
            "heroku_security.li",
            "<tg-emoji emoji-id=4974307891025543730>▫️</tg-emoji> <b><a href=\"tg://user?id={}\">{}</a></b>",
        );
        let users_block = if group.is_empty() {
            s.label(
                "heroku_security.no_users",
                "<tg-emoji emoji-id=5870772616305839506>👥</tg-emoji> <b>Нет пользователей</b>",
            )
            .to_owned()
        } else {
            let rows = group
                .iter()
                .map(|&id| {
                    let id_str = id.to_string();
                    let label = escape(&self.display_name(id, None));
                    fmt_pos(li, &[&id_str, &label])
                })
                .collect::<Vec<_>>()
                .join("\n");
            fmt_pos(
                s.label(
                    "heroku_security.users_list",
                    "<tg-emoji emoji-id=5870772616305839506>👥</tg-emoji> <b>Пользователи:</b>\n{}\n",
                ),
                &[&rows],
            )
        };

        let mut group_rules: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.is_active(ts) && matches!(&r.target, Target::Group(g) if g == name))
            .collect();
        group_rules.sort_by(|a, b| a.command.cmp(&b.command));

        let perms_block = if group_rules.is_empty() {
            s.label(
                "heroku_security.no_permissions",
                "<tg-emoji emoji-id=5870450390679425417>🗒</tg-emoji> <b>Нет разрешений</b>",
            )
            .to_owned()
        } else {
            let rows = group_rules
                .into_iter()
                .map(|r| {
                    let expiry = if r.expires == 0 {
                        "навсегда".to_string()
                    } else {
                        format!("осталось {}", format_duration(r.expires.saturating_sub(ts)))
                    };
                    format!(
                        "{EMOJI_BULLET} <b>команду</b> <code>{}</code> <b>{expiry}</b>",
                        escape(&r.command)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            fmt_pos(
                s.label(
                    "heroku_security.permissions_list",
                    "<tg-emoji emoji-id=5870450390679425417>🗒</tg-emoji> <b>Права доступа:</b>\n{}\n",
                ),
                &[&rows],
            )
        };

        Some(fmt_pos(
            s.label(
                "heroku_security.sgroup_info",
                "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Информация о группе безопасности</b> <code>{}</code>:\n\n{}\n{}",
            ),
            &[&escape(name), &users_block, &perms_block],
        ))
    }

    fn format_ownerlist(&self, owner_id: i64, owner_name: &str, s: &Settings) -> String {
        let mut ids = Vec::new();
        if owner_id > 0 {
            ids.push(owner_id);
        }
        for &id in &self.operators {
            if id != owner_id {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return s
                .label(
                    "heroku_security.no_owner",
                    "<tg-emoji emoji-id=5386399931378440814>😎</tg-emoji> <b>Нет пользователей в группе</b> <code>owner</code>",
                )
                .into();
        }
        let li = s.label(
            "heroku_security.li",
            "<tg-emoji emoji-id=4974307891025543730>▫️</tg-emoji> <b><a href=\"tg://user?id={}\">{}</a></b>",
        );
        let rows = ids
            .into_iter()
            .map(|id| {
                let fallback = (id == owner_id && !owner_name.is_empty()).then_some(owner_name);
                let label = escape(&self.display_name(id, fallback));
                let id_str = id.to_string();
                let mut line = fmt_pos(li, &[&id_str, &label]);
                if let Some(prefixes) = s.personal_prefixes.get(&id).filter(|p| !p.is_empty()) {
                    let joined = prefixes
                        .iter()
                        .map(|p| format!("<code>{}</code>", escape(p)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    line.push_str(&format!(" ({joined})"));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n");
        fmt_pos(
            s.label(
                "heroku_security.owner_list",
                "<tg-emoji emoji-id=5386399931378440814>😎</tg-emoji> <b>Пользователи группы</b> <code>owner</code><b>:</b>\n\n<blockquote expandable>{}</blockquote>",
            ),
            &[&rows],
        )
    }
}

struct ResolvedUser {
    id: i64,
    name: String,
    url: String,
}

enum UserLookup {
    Found(ResolvedUser),
    Missing,
    NotFound,
    NotAUser,
}

struct ResolvedChat {
    id: i64,
    name: String,
    url: String,
}

enum ChatLookup {
    Found(ResolvedChat),
    Missing,
    NotFound,
}

enum ResolvedTarget {
    User(ResolvedUser),
    Chat(ResolvedChat),
    Group(String),
}

impl ResolvedTarget {
    fn to_target(&self) -> Target {
        match self {
            Self::User(u) => Target::User(u.id),
            Self::Chat(c) => Target::Chat(c.id),
            Self::Group(g) => Target::Group(g.clone()),
        }
    }

    fn kind_dative(&self) -> &'static str {
        match self {
            Self::User(_) => "пользователю",
            Self::Chat(_) => "чату",
            Self::Group(_) => "группе безопасности",
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::User(u) => &u.name,
            Self::Chat(c) => &c.name,
            Self::Group(g) => g,
        }
    }

    fn url(&self) -> &str {
        match self {
            Self::User(u) => &u.url,
            Self::Chat(c) => &c.url,
            Self::Group(_) => "",
        }
    }

    fn format_added(&self, cmd: &str, duration_secs: u64) -> String {
        let kind = self.kind_dative();
        let name = escape(self.name());
        let cmd = escape(cmd);
        let for_time = format_duration_for(duration_secs);
        if let Some(url) = safe_url(self.url()) {
            format!(
                "🔐 <b>Вы выдали {kind} <a href=\"{url}\">{name}</a> право использовать команду</b> <code>{cmd}</code> <b>{for_time}</b>"
            )
        } else {
            format!(
                "🔐 <b>Вы выдали {kind}</b> <code>{name}</code> <b>право использовать команду</b> <code>{cmd}</code> <b>{for_time}</b>"
            )
        }
    }

    fn format_removed_rule(&self, cmd: &str) -> String {
        let name = escape(self.name());
        let cmd = escape(cmd);
        if let Some(url) = safe_url(self.url()) {
            format!(
                "{EMOJI_KEY} <b>Удалено правило безопасности для <a href=\"{url}\">{name}</a> (</b><code>{cmd}</code><b>)</b>"
            )
        } else {
            format!(
                "{EMOJI_KEY} <b>Удалено правило безопасности для</b> <code>{name}</code> <b>(</b><code>{cmd}</code><b>)</b>"
            )
        }
    }

    fn format_cleared_rules(&self) -> String {
        let name = escape(self.name());
        if let Some(url) = safe_url(self.url()) {
            format!(
                "{EMOJI_KEY} <b>Правила таргетированной безопасности для <a href=\"{url}\">{name}</a> удалены</b>"
            )
        } else {
            format!(
                "{EMOJI_KEY} <b>Правила таргетированной безопасности для</b> <code>{name}</code> <b>удалены</b>"
            )
        }
    }
}

fn self_id(ctx: &Context<'_>) -> Option<i64> {
    if ctx.me_id > 0 {
        Some(ctx.me_id)
    } else {
        ctx.msg
            .sender_id()
            .and_then(|id| id.bot_api_dialog_id())
            .filter(|id| *id > 0)
    }
}

fn peer_user_meta(peer: Option<&Peer>, id: i64, access: &Access) -> (String, String) {
    match peer {
        Some(Peer::User(u)) => {
            let full = u.full_name();
            let name = if !full.is_empty() {
                full
            } else if let Some(un) = u.username() {
                format!("@{un}")
            } else {
                access.display_name(id, None)
            };
            let url = u
                .username()
                .map(|un| format!("https://t.me/{un}"))
                .unwrap_or_else(|| format!("tg://user?id={id}"));
            (name, url)
        }
        Some(peer) => (
            peer.name()
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| access.display_name(id, None)),
            format!("tg://user?id={id}"),
        ),
        None => (access.display_name(id, None), format!("tg://user?id={id}")),
    }
}

async fn resolve_user(
    ctx: &Context<'_>,
    access: &Access,
    raw: &str,
) -> Result<UserLookup, Box<dyn std::error::Error>> {
    match parse_user_token(raw) {
        UserToken::UserId(id) => Ok(UserLookup::Found(ResolvedUser {
            id,
            name: access.display_name(id, None),
            url: format!("tg://user?id={id}"),
        })),
        UserToken::NonUserId(_) => Ok(UserLookup::NotAUser),
        UserToken::Invalid => Ok(UserLookup::NotFound),
        UserToken::Username(username) => {
            let Ok(Some(peer)) = ctx.client.resolve_username(username).await else {
                return Ok(UserLookup::NotFound);
            };
            match peer {
                Peer::User(u) => {
                    let Some(id) = u.id().bot_api_dialog_id().filter(|v| *v > 0) else {
                        return Ok(UserLookup::NotFound);
                    };
                    let full = u.full_name();
                    let name = if !full.is_empty() {
                        full
                    } else if let Some(un) = u.username() {
                        format!("@{un}")
                    } else {
                        id.to_string()
                    };
                    let url = u
                        .username()
                        .map(|un| format!("https://t.me/{un}"))
                        .unwrap_or_else(|| format!("tg://user?id={id}"));
                    Ok(UserLookup::Found(ResolvedUser { id, name, url }))
                }
                _ => Ok(UserLookup::NotAUser),
            }
        }
        UserToken::Empty => {
            if let Some(reply) = ctx.msg.get_reply().await? {
                if reply.sender_id() == Some(PeerId::self_user()) {
                    if let Some(id) = self_id(ctx) {
                        let name = if ctx.owner_name.is_empty() {
                            id.to_string()
                        } else {
                            ctx.owner_name.to_owned()
                        };
                        return Ok(UserLookup::Found(ResolvedUser {
                            id,
                            name,
                            url: format!("tg://user?id={id}"),
                        }));
                    }
                }
                let Some(id) = reply.sender_id().and_then(|p| p.bot_api_dialog_id()) else {
                    return Ok(UserLookup::NotAUser);
                };
                if id <= 0 {
                    return Ok(UserLookup::NotAUser);
                }
                let (name, url) = peer_user_meta(reply.sender(), id, access);
                return Ok(UserLookup::Found(ResolvedUser { id, name, url }));
            }
            if let Some(peer_id) = ctx.msg.peer_id().bot_api_dialog_id().filter(|id| *id > 0) {
                if Some(peer_id) != self_id(ctx) {
                    let (name, url) = peer_user_meta(ctx.msg.peer(), peer_id, access);
                    return Ok(UserLookup::Found(ResolvedUser {
                        id: peer_id,
                        name,
                        url,
                    }));
                }
            }
            Ok(UserLookup::Missing)
        }
    }
}

async fn resolve_chat(ctx: &Context<'_>, access: &Access, raw: &str) -> ChatLookup {
    let raw = raw.trim();
    if raw.is_empty() {
        let Some(id) = ctx.msg.peer_id().bot_api_dialog_id().filter(|id| *id < 0) else {
            return ChatLookup::Missing;
        };
        let (name, url) = match ctx.msg.peer() {
            Some(peer) => {
                let name = peer
                    .name()
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| access.display_name(id, None));
                let url = peer
                    .username()
                    .map(|un| format!("https://t.me/{un}"))
                    .unwrap_or_default();
                (name, url)
            }
            None => (access.display_name(id, None), String::new()),
        };
        return ChatLookup::Found(ResolvedChat { id, name, url });
    }
    if let Ok(id) = raw.parse::<i64>() {
        if id >= 0 {
            return ChatLookup::NotFound;
        }
        return ChatLookup::Found(ResolvedChat {
            id,
            name: access.display_name(id, None),
            url: String::new(),
        });
    }
    let UserToken::Username(username) = parse_user_token(raw) else {
        return ChatLookup::NotFound;
    };
    let Ok(Some(peer)) = ctx.client.resolve_username(username).await else {
        return ChatLookup::NotFound;
    };
    if matches!(peer, Peer::User(_)) {
        return ChatLookup::NotFound;
    }
    let Some(id) = peer.id().bot_api_dialog_id().filter(|v| *v < 0) else {
        return ChatLookup::NotFound;
    };
    let name = peer
        .name()
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("@{username}"));
    let url = peer
        .username()
        .map(|un| format!("https://t.me/{un}"))
        .unwrap_or_default();
    ChatLookup::Found(ResolvedChat { id, name, url })
}

pub async fn run(ctx: Context<'_>) -> Reply {
    let mut next = ctx.settings.clone();
    let mut args = ctx.args.split_whitespace();
    let first = args.next().unwrap_or("");
    let no_args = ctx
        .settings
        .label(
            "heroku_security.no_args",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Не указаны аргументы</b>",
        )
        .to_owned();
    let no_user = ctx
        .settings
        .label(
            "heroku_security.no_user",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Укажи, кому выдавать права</b>",
        )
        .to_owned();
    let not_a_user = ctx
        .settings
        .label(
            "heroku_security.not_a_user",
            "<tg-emoji emoji-id=5447644880824181073>⚠️</tg-emoji> <b>Указанная цель - не пользователь</b>",
        )
        .to_owned();
    let self_err = ctx
        .settings
        .label(
            "heroku_security.self",
            "<tg-emoji emoji-id=5447644880824181073>⚠️</tg-emoji> <b>Нельзя управлять своими правами!</b>",
        )
        .to_owned();
    let no_target = ctx
        .settings
        .label(
            "heroku_security.no_target",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Не указана цель правила безопасности</b>",
        )
        .to_owned();
    let no_rule = ctx
        .settings
        .label(
            "heroku_security.no_rule",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Не указано правило безопасности (модуль или команда)</b>",
        )
        .to_owned();
    let no_rules = ctx
        .settings
        .label(
            "heroku_security.no_rules",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Нет таргетированных правил безопасности</b>",
        )
        .to_owned();
    let invalid_user = ctx
        .settings
        .label(
            "settings.invalid_id_or_username",
            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> Указан неверный id/имя пользователя",
        )
        .to_owned();
    let invalid_args = format!("{EMOJI_BAN} <b>Проверь аргументы команды</b>");
    let ts = now();

    let answer = match ctx.cmd {
        "ownerlist" => {
            let owner = self_id(&ctx).unwrap_or(0);
            return Ok(next
                .access
                .format_ownerlist(owner, ctx.owner_name, ctx.settings));
        }
        "owneradd" => {
            let Ok(parsed) = parse_owneradd_args(ctx.args) else {
                return Ok(ctx
                    .settings
                    .label(
                        "heroku_security.owneradd_usage",
                        "<tg-emoji emoji-id=5870609858520158157>ℹ</tg-emoji> <b>Использование:</b> <code>owneradd [пользователь или ответ] [-f] [-n] [-p префикс]...</code>",
                    )
                    .into());
            };
            let allow_long =
                config::value(ctx.settings, "Settings.allow_nonstandart_prefixes") == "true";
            if !validate_prefixes(&parsed.prefixes, allow_long) {
                return Ok(ctx
                    .settings
                    .label(
                        "heroku_security.owner_prefix_invalid",
                        "<tg-emoji emoji-id=5121063440311386962>❌</tg-emoji> <b>Каждый префикс — один символ без пробелов, кроме s; для длинных включи нестандартные префиксы.</b>",
                    )
                    .into());
            }
            let u = match resolve_user(&ctx, &next.access, parsed.target.unwrap_or("")).await? {
                UserLookup::Found(u) => u,
                UserLookup::NotAUser => return Ok(not_a_user),
                UserLookup::NotFound => return Ok(invalid_user),
                UserLookup::Missing => return Ok(no_user),
            };
            if Some(u.id) == self_id(&ctx) {
                return Ok(self_err);
            }
            let id_str = u.id.to_string();
            let esc_name = escape(&u.name);
            if next.access.operators.contains(&u.id) {
                return Ok(fmt_pos(
                    ctx.settings.label(
                        "heroku_security.owner_exists",
                        "<tg-emoji emoji-id=5872988737826197458>⛔</tg-emoji> <b>Нельзя добавить: <a href=\"tg://user?id={}\">{}</a> уже есть в списке овнеров.</b>",
                    ),
                    &[&id_str, &esc_name],
                ));
            }
            let prefix_block = if parsed.prefixes.is_empty() {
                String::new()
            } else {
                let joined = parsed.prefixes.join(" ");
                format!(
                    "\n\n{}",
                    fmt_pos(
                        ctx.settings.label(
                            "heroku_security.owner_prefix",
                            "<tg-emoji emoji-id=5873204392429096339>⌨</tg-emoji> <b>Персональный префикс:</b> <code>{}</code>",
                        ),
                        &[&escape(&joined)],
                    )
                )
            };
            if !parsed.force {
                let warning = fmt_pos(
                    ctx.settings.label(
                        "heroku_security.warning",
                        "⚠️ <b>Ты действительно хочешь добавить <a href=\"tg://user?id={}\">{}</a> в группу</b> <code>{}</code><b>!\nЭто действие может передать частичный или полный доступ к юзерботу этому пользователю!</b>",
                    ),
                    &[&id_str, &esc_name, "owner"],
                );
                let confirm = owneradd_confirm_cmd(&ctx.settings.prefix, &parsed, u.id);
                return Ok(format!(
                    "{warning}{prefix_block}\n\n\
                     {EMOJI_LOCK} <i>Операторы получают доступ к</i> <code>ping</code>, <code>uptime</code>, <code>version</code>, <code>id</code> <i>и командам внешних модулей.</i>\n\
                     <b>Подтверждение:</b> <code>{}</code>",
                    escape(&confirm)
                ));
            }
            next.access.operators.insert(u.id);
            next.access.remember(u.id, &u.name);
            if !parsed.prefixes.is_empty() {
                next.personal_prefixes.insert(
                    u.id,
                    parsed.prefixes.iter().map(|p| (*p).to_owned()).collect(),
                );
            }
            if parsed.nonick {
                add_nonick_user(&mut next.ui, u.id);
            }
            let added = fmt_pos(
                ctx.settings.label(
                    "heroku_security.owner_added",
                    "<tg-emoji emoji-id=5386399931378440814>😎</tg-emoji> <b><a href=\"tg://user?id={}\">{}</a> добавлен в группу</b> <code>owner</code>",
                ),
                &[&id_str, &esc_name],
            );
            let nonick_block = if parsed.nonick {
                "\n\n🪄 <b>NoNick включен для этого пользователя</b>".to_owned()
            } else {
                format!(
                    "\n\n🔰 <i>Хочешь включить NoNick для этого пользователя? Ответь на сообщение пользователя командой</i> <code>{}nonickuser</code>",
                    escape(&ctx.settings.prefix)
                )
            };
            format!("{added}{prefix_block}{nonick_block}")
        }
        "ownerrm" => {
            let force = matches!(first, "-f" | "--force");
            let target = if force {
                args.next().unwrap_or("")
            } else {
                first
            };
            if args.next().is_some() {
                return Ok(invalid_args);
            }
            let u = match resolve_user(&ctx, &next.access, target).await? {
                UserLookup::Found(u) => u,
                UserLookup::NotAUser => return Ok(not_a_user),
                UserLookup::NotFound => return Ok(invalid_user),
                UserLookup::Missing => return Ok(no_user),
            };
            if Some(u.id) == self_id(&ctx) {
                return Ok(self_err);
            }
            next.access.operators.remove(&u.id);
            prune_prefix_if_unused(&mut next, u.id);
            let id_str = u.id.to_string();
            let esc_name = escape(&u.name);
            fmt_pos(
                ctx.settings.label(
                    "heroku_security.owner_removed",
                    "<tg-emoji emoji-id=5386399931378440814>😎</tg-emoji> <b><a href=\"tg://user?id={}\">{}</a> удален из группы</b> <code>owner</code>",
                ),
                &[&id_str, &esc_name],
            )
        }
        "querysec" => {
            if ctx.runtime.bot.is_some() && first.is_empty() {
                return config::open(&ctx, "querysec").await;
            }
            if args.next().is_some() {
                return Ok(format!(
                    "{EMOJI_INFO} <b>Использование:</b> <code>{}querysec [on|off]</code>",
                    escape(&ctx.settings.prefix)
                ));
            }
            next.access.inline = match first.to_ascii_lowercase().as_str() {
                "" => !next.access.inline,
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    return Ok(format!(
                        "{EMOJI_INFO} <b>Использование:</b> <code>{}querysec [on|off]</code>",
                        escape(&ctx.settings.prefix)
                    ));
                }
            };
            format!(
                "{EMOJI_LOCK} <b>Inline-запросы операторов:</b> {}",
                if next.access.inline {
                    "✅ Включены"
                } else {
                    "❌ Выключены"
                }
            )
        }
        "inlinesec" => {
            if first.is_empty() {
                if ctx.runtime.bot.is_some() {
                    return config::open(&ctx, "inlinesec").await;
                }
                let header = format!(
                    "🔐 <b>Inline-команды операторов</b>\n<b>Inline-запросы:</b> {}",
                    if next.access.inline {
                        "✅ Включены"
                    } else {
                        "❌ Выключены"
                    }
                );
                if ctx.settings.external.is_empty() {
                    return Ok(format!("{header}\n\n<i>Нет команд внешних модулей</i>"));
                }
                let rows = ctx
                    .settings
                    .external
                    .iter()
                    .map(|c| {
                        format!(
                            "{} <code>{}</code>",
                            if next.access.inline_commands.contains(c) {
                                "✅"
                            } else {
                                "🚫"
                            },
                            escape(c)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(format!(
                    "{header}\n\n<blockquote expandable>{rows}</blockquote>"
                ));
            }
            if args.next().is_some() {
                return Ok(invalid_args);
            }
            let cmd = normalize_command(first, ctx.settings);
            if cmd.is_empty() {
                return Ok(no_args);
            }
            if !ctx.settings.external.contains(&cmd) {
                if known(&cmd) {
                    return Ok(format!(
                        "{EMOJI_BAN} <b>Команда</b> <code>{}</code> <b>— встроенная.</b>\n<i>Inline-доступ настраивается только для команд внешних модулей</i>",
                        escape(&cmd)
                    ));
                }
                return Ok(no_command_msg(ctx.settings, &cmd));
            }
            let enabled = if next.access.inline_commands.remove(&cmd) {
                false
            } else {
                next.access.inline_commands.insert(cmd.clone());
                true
            };
            format!(
                "🔐 <b>Inline-команда</b> <code>{}</code><b>:</b> {}",
                escape(&cmd),
                if enabled {
                    "✅ Включена"
                } else {
                    "🚫 Выключена"
                }
            )
        }
        "security" => {
            if args.next().is_some() {
                return Ok(invalid_args);
            }
            let cmd = normalize_command(first, ctx.settings);
            return Ok(next.access.format_security_at(&cmd, ts, ctx.settings));
        }
        "sgroups" => {
            return Ok(next.access.format_sgroups_at(ts, ctx.settings));
        }
        "sgroup" => {
            if first.is_empty() {
                return Ok(no_args);
            }
            if args.next().is_some() {
                return Ok(sgroup_not_found(ctx.settings, ctx.args.trim()));
            }
            let Some(info) = next.access.format_sgroup_at(first, ts, ctx.settings) else {
                return Ok(sgroup_not_found(ctx.settings, first));
            };
            return Ok(info);
        }
        "newsgroup" => {
            if first.is_empty() {
                return Ok(no_args);
            }
            if !valid_group_name(first) || args.next().is_some() {
                return Ok(ctx
                    .settings
                    .label(
                        "heroku_security.invalid_name",
                        "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Неправильное имя</b>",
                    )
                    .into());
            }
            if next.access.groups.contains_key(first) {
                return Ok(fmt_pos(
                    ctx.settings.label(
                        "heroku_security.sgroup_already_exists",
                        "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Группа безопасности</b> <code>{}</code> <b>уже существует</b>",
                    ),
                    &[&escape(first)],
                ));
            }
            next.access.groups.insert(first.into(), BTreeSet::new());
            fmt_pos(
                ctx.settings.label(
                    "heroku_security.created_sgroup",
                    "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Создана группа безопасности</b> <code>{}</code>",
                ),
                &[&escape(first)],
            )
        }
        "delsgroup" => {
            if first.is_empty() {
                return Ok(no_args);
            }
            if args.next().is_some() {
                return Ok(sgroup_not_found(ctx.settings, ctx.args.trim()));
            }
            let Some(members) = next.access.groups.remove(first) else {
                return Ok(sgroup_not_found(ctx.settings, first));
            };
            next.access
                .rules
                .retain(|r| !matches!(&r.target, Target::Group(g) if g == first));
            for id in members {
                prune_prefix_if_unused(&mut next, id);
            }
            fmt_pos(
                ctx.settings.label(
                    "heroku_security.deleted_sgroup",
                    "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Группа безопасности</b> <code>{}</code> <b>удалена</b>",
                ),
                &[&escape(first)],
            )
        }
        "sgroupadd" | "sgroupdel" => {
            if first.is_empty() {
                return Ok(no_args);
            }
            let target_raw = args.next().unwrap_or("");
            if args.next().is_some() {
                return Ok(no_args);
            }
            if !next.access.groups.contains_key(first) {
                return Ok(sgroup_not_found(ctx.settings, first));
            }
            let u = match resolve_user(&ctx, &next.access, target_raw).await? {
                UserLookup::Found(u) => u,
                UserLookup::NotAUser => return Ok(not_a_user),
                UserLookup::NotFound => return Ok(invalid_user),
                UserLookup::Missing => return Ok(no_args),
            };
            let esc_user = escape(&u.name);
            let esc_group = escape(first);
            if ctx.cmd == "sgroupadd" {
                let inserted = next
                    .access
                    .groups
                    .get_mut(first)
                    .expect("group checked above")
                    .insert(u.id);
                if !inserted {
                    return Ok(fmt_pos(
                        ctx.settings.label(
                            "heroku_security.user_already_in_sgroup",
                            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Пользователь</b> <code>{}</code> <b>уже состоит в группе безопасности</b> <code>{}</code>",
                        ),
                        &[&esc_user, &esc_group],
                    ));
                }
                next.access.remember(u.id, &u.name);
                fmt_pos(
                    ctx.settings.label(
                        "heroku_security.user_added_to_sgroup",
                        "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Пользователь</b> <code>{}</code> <b>добавлен в группу безопасности</b> <code>{}</code>",
                    ),
                    &[&esc_user, &esc_group],
                )
            } else {
                let removed = next
                    .access
                    .groups
                    .get_mut(first)
                    .expect("group checked above")
                    .remove(&u.id);
                if !removed {
                    return Ok(fmt_pos(
                        ctx.settings.label(
                            "heroku_security.user_not_in_sgroup",
                            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Пользователь</b> <code>{}</code> <b>не состоит в группе безопасности</b> <code>{}</code>",
                        ),
                        &[&esc_user, &esc_group],
                    ));
                }
                prune_prefix_if_unused(&mut next, u.id);
                fmt_pos(
                    ctx.settings.label(
                        "heroku_security.user_removed_from_sgroup",
                        "<tg-emoji emoji-id=5870704313440932932>🔒</tg-emoji> <b>Пользователь</b> <code>{}</code> <b>удален из группы</b> <code>{}</code>",
                    ),
                    &[&esc_user, &esc_group],
                )
            }
        }
        "blacklistuser" | "unblacklistuser" => {
            if args.next().is_some() {
                return Ok(ctx
                    .settings
                    .label(
                        "settings.too_many_args",
                        "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Слишком много аргументов</b>",
                    )
                    .into());
            }
            let u = match resolve_user(&ctx, &next.access, first).await? {
                UserLookup::Found(u) => u,
                UserLookup::NotAUser => return Ok(not_a_user),
                UserLookup::NotFound => return Ok(invalid_user),
                UserLookup::Missing => {
                    let (key, fallback) = if ctx.cmd == "blacklistuser" {
                        (
                            "settings.who_to_blacklist",
                            "<tg-emoji emoji-id=5382187118216879236>❓</tg-emoji> <b>Кого заблокировать то?</b>",
                        )
                    } else {
                        (
                            "settings.who_to_unblacklist",
                            "<tg-emoji emoji-id=5382187118216879236>❓</tg-emoji> <b>Кого разблокировать то?</b>",
                        )
                    };
                    return Ok(ctx.settings.label(key, fallback).into());
                }
            };
            if Some(u.id) == self_id(&ctx) {
                return Ok(self_err);
            }
            next.access.remember(u.id, &u.name);
            let link = format!("<a href=\"tg://user?id={}\">{}</a>", u.id, escape(&u.name));
            if ctx.cmd == "blacklistuser" {
                next.access.blocked.insert(u.id);
                fmt_pos(
                    ctx.settings.label(
                        "settings.user_blacklisted",
                        "<tg-emoji emoji-id=5197474765387864959>👍</tg-emoji> <b>Пользователь {} добавлен в черный список юзербота</b>",
                    ),
                    &[&link],
                )
            } else {
                next.access.blocked.remove(&u.id);
                fmt_pos(
                    ctx.settings.label(
                        "settings.user_unblacklisted",
                        "<tg-emoji emoji-id=5197474765387864959>👍</tg-emoji> <b>Пользователь {} удален из черного списка юзербота</b>",
                    ),
                    &[&link],
                )
            }
        }
        "tsec" => {
            if first.is_empty() {
                return Ok(next
                    .access
                    .format_rules_at(&RuleFilter::All, ts, ctx.settings));
            }
            let rest: Vec<&str> = args.collect();
            let kind = first.to_ascii_lowercase();
            let (resolved, cmd_raw, dur_raw) = match kind.as_str() {
                "user" => {
                    if rest.is_empty() {
                        let filter = match resolve_user(&ctx, &next.access, "").await? {
                            UserLookup::Found(u) => RuleFilter::Exact(Target::User(u.id)),
                            UserLookup::NotAUser => return Ok(not_a_user),
                            UserLookup::Missing | UserLookup::NotFound => RuleFilter::Users,
                        };
                        return Ok(next.access.format_rules_at(&filter, ts, ctx.settings));
                    }
                    let (u, cmd_idx) = if is_explicit_target_token(rest[0]) {
                        match resolve_user(&ctx, &next.access, rest[0]).await? {
                            UserLookup::Found(u) => (u, 1),
                            UserLookup::NotAUser => return Ok(not_a_user),
                            UserLookup::Missing | UserLookup::NotFound => return Ok(no_target),
                        }
                    } else {
                        match resolve_user(&ctx, &next.access, "").await? {
                            UserLookup::Found(u) => (u, 0),
                            UserLookup::NotAUser => return Ok(not_a_user),
                            UserLookup::Missing | UserLookup::NotFound => return Ok(no_target),
                        }
                    };
                    if cmd_idx == rest.len() {
                        return Ok(next.access.format_rules_at(
                            &RuleFilter::Exact(Target::User(u.id)),
                            ts,
                            ctx.settings,
                        ));
                    }
                    if rest.len() > cmd_idx + 2 {
                        return Ok(invalid_args);
                    }
                    if Some(u.id) == self_id(&ctx) {
                        return Ok(self_err);
                    }
                    if next.access.operators.contains(&u.id) {
                        return Ok(ctx
                            .settings
                            .label(
                                "heroku_security.owner_target",
                                "<tg-emoji emoji-id=5447644880824181073>⚠️</tg-emoji> <b>Этот пользователь - владелец, его права не могут управляться таргетированной безопасностью</b>",
                            )
                            .into());
                    }
                    (
                        ResolvedTarget::User(u),
                        rest[cmd_idx],
                        rest.get(cmd_idx + 1).copied().unwrap_or(""),
                    )
                }
                "chat" => {
                    if rest.is_empty() {
                        let filter =
                            match ctx.msg.peer_id().bot_api_dialog_id().filter(|id| *id < 0) {
                                Some(id) => RuleFilter::Exact(Target::Chat(id)),
                                None => RuleFilter::Chats,
                            };
                        return Ok(next.access.format_rules_at(&filter, ts, ctx.settings));
                    }
                    let (chat, cmd_idx) = if is_explicit_target_token(rest[0]) {
                        match resolve_chat(&ctx, &next.access, rest[0]).await {
                            ChatLookup::Found(c) => (c, 1),
                            ChatLookup::Missing | ChatLookup::NotFound => return Ok(no_target),
                        }
                    } else {
                        match resolve_chat(&ctx, &next.access, "").await {
                            ChatLookup::Found(c) => (c, 0),
                            ChatLookup::Missing | ChatLookup::NotFound => return Ok(no_target),
                        }
                    };
                    if cmd_idx == rest.len() {
                        return Ok(next.access.format_rules_at(
                            &RuleFilter::Exact(Target::Chat(chat.id)),
                            ts,
                            ctx.settings,
                        ));
                    }
                    if rest.len() > cmd_idx + 2 {
                        return Ok(invalid_args);
                    }
                    (
                        ResolvedTarget::Chat(chat),
                        rest[cmd_idx],
                        rest.get(cmd_idx + 1).copied().unwrap_or(""),
                    )
                }
                "sgroup" => {
                    if rest.is_empty() {
                        return Ok(next.access.format_rules_at(
                            &RuleFilter::Groups,
                            ts,
                            ctx.settings,
                        ));
                    }
                    let group_name = rest[0];
                    if !next.access.groups.contains_key(group_name) {
                        return Ok(sgroup_not_found(ctx.settings, group_name));
                    }
                    if rest.len() == 1 {
                        return Ok(next.access.format_rules_at(
                            &RuleFilter::Exact(Target::Group(group_name.into())),
                            ts,
                            ctx.settings,
                        ));
                    }
                    if rest.len() > 3 {
                        return Ok(invalid_args);
                    }
                    (
                        ResolvedTarget::Group(group_name.into()),
                        rest[1],
                        rest.get(2).copied().unwrap_or(""),
                    )
                }
                _ if rest.is_empty() && is_explicit_target_token(first) => {
                    let target = if let Ok(id) = first.parse::<i64>() {
                        if id > 0 {
                            Target::User(id)
                        } else if id < 0 {
                            Target::Chat(id)
                        } else {
                            return Ok(no_target);
                        }
                    } else if let UserToken::Username(username) = parse_user_token(first) {
                        let Ok(Some(peer)) = ctx.client.resolve_username(username).await else {
                            return Ok(no_target);
                        };
                        let Some(id) = peer.id().bot_api_dialog_id() else {
                            return Ok(no_target);
                        };
                        if matches!(peer, Peer::User(_)) && id > 0 {
                            Target::User(id)
                        } else if id < 0 {
                            Target::Chat(id)
                        } else {
                            return Ok(no_target);
                        }
                    } else {
                        return Ok(no_target);
                    };
                    return Ok(next.access.format_rules_at(
                        &RuleFilter::Exact(target),
                        ts,
                        ctx.settings,
                    ));
                }
                _ => {
                    return Ok(ctx
                        .settings
                        .label(
                            "heroku_security.what",
                            "<tg-emoji emoji-id=5210952531676504517>🚫</tg-emoji> <b>Вам нужно указать тип цели первым аргументом (</b><code>user</code><b>,</b> <code>chat</code> <b>или</b> <code>sgroup</code><b>)</b>",
                        )
                        .into());
                }
            };

            let cmd = normalize_command(cmd_raw, ctx.settings);
            if cmd.is_empty() {
                return Ok(no_rule);
            }
            if !shareable(&cmd, ctx.settings) {
                if !known(&cmd) {
                    return Ok(no_command_msg(ctx.settings, &cmd));
                }
                return Ok(format!(
                    "{EMOJI_LOCK} <b>Для таргетированной безопасности разрешены только</b> <code>ping</code>, <code>uptime</code>, <code>version</code>, <code>id</code> <b>и команды внешних модулей</b>"
                ));
            }
            let Some(seconds) = duration(dur_raw) else {
                return Ok(format!(
                    "{EMOJI_BAN} <b>Неверный формат времени</b> <code>{}</code>\n<i>Примеры:</i> <code>10s</code>, <code>5m</code>, <code>2h</code>, <code>1d</code>, <code>1w</code>",
                    escape(dur_raw)
                ));
            };
            let expires = if seconds == 0 {
                0
            } else {
                let Some(t) = ts.checked_add(seconds) else {
                    return Ok(invalid_args);
                };
                t
            };

            let target = resolved.to_target();
            match &resolved {
                ResolvedTarget::User(u) => next.access.remember(u.id, &u.name),
                ResolvedTarget::Chat(c) => next.access.remember(c.id, &c.name),
                ResolvedTarget::Group(_) => {}
            }
            next.access.prune_expired(ts);
            next.access
                .rules
                .retain(|r| !(r.target == target && r.command == cmd));
            next.access.rules.push(Rule {
                target,
                command: cmd.clone(),
                expires,
                entity_name: resolved.name().to_owned(),
                entity_url: resolved.url().to_owned(),
            });
            resolved.format_added(&cmd, seconds)
        }
        "tsecrm" | "tsecclr" => {
            let rest: Vec<&str> = args.collect();
            let kind = first.to_ascii_lowercase();
            let (mut resolved, cmd) = if ctx.cmd == "tsecclr" {
                let target = match kind.as_str() {
                    "user" => {
                        if rest.len() > 1 {
                            return Ok(invalid_args);
                        }
                        match resolve_user(&ctx, &next.access, rest.first().copied().unwrap_or(""))
                            .await?
                        {
                            UserLookup::Found(u) => ResolvedTarget::User(u),
                            UserLookup::NotAUser => return Ok(not_a_user),
                            UserLookup::Missing | UserLookup::NotFound => return Ok(no_target),
                        }
                    }
                    "chat" => {
                        if rest.len() > 1 {
                            return Ok(invalid_args);
                        }
                        match resolve_chat(&ctx, &next.access, rest.first().copied().unwrap_or(""))
                            .await
                        {
                            ChatLookup::Found(c) => ResolvedTarget::Chat(c),
                            ChatLookup::Missing | ChatLookup::NotFound => return Ok(no_target),
                        }
                    }
                    "sgroup" => {
                        let Some(&group_name) = rest.first() else {
                            return Ok(no_target);
                        };
                        if rest.len() > 1 {
                            return Ok(invalid_args);
                        }
                        if !next.access.groups.contains_key(group_name) {
                            return Ok(sgroup_not_found(ctx.settings, group_name));
                        }
                        ResolvedTarget::Group(group_name.into())
                    }
                    _ => return Ok(no_target),
                };
                (target, String::new())
            } else {
                match kind.as_str() {
                    "user" => {
                        if rest.is_empty() {
                            return Ok(no_rule);
                        }
                        let (u, cmd_idx) = if is_explicit_target_token(rest[0]) {
                            match resolve_user(&ctx, &next.access, rest[0]).await? {
                                UserLookup::Found(u) => (u, 1),
                                UserLookup::NotAUser => return Ok(not_a_user),
                                UserLookup::Missing | UserLookup::NotFound => return Ok(no_target),
                            }
                        } else {
                            match resolve_user(&ctx, &next.access, "").await? {
                                UserLookup::Found(u) => (u, 0),
                                UserLookup::NotAUser => return Ok(not_a_user),
                                UserLookup::Missing | UserLookup::NotFound => return Ok(no_target),
                            }
                        };
                        if cmd_idx == rest.len() {
                            return Ok(no_rule);
                        }
                        if rest.len() > cmd_idx + 1 {
                            return Ok(invalid_args);
                        }
                        let cmd = normalize_command(rest[cmd_idx], ctx.settings);
                        if cmd.is_empty() {
                            return Ok(no_rule);
                        }
                        (ResolvedTarget::User(u), cmd)
                    }
                    "chat" => {
                        if rest.is_empty() {
                            return Ok(no_rule);
                        }
                        let (c, cmd_idx) = if is_explicit_target_token(rest[0]) {
                            match resolve_chat(&ctx, &next.access, rest[0]).await {
                                ChatLookup::Found(c) => (c, 1),
                                ChatLookup::Missing | ChatLookup::NotFound => return Ok(no_target),
                            }
                        } else {
                            match resolve_chat(&ctx, &next.access, "").await {
                                ChatLookup::Found(c) => (c, 0),
                                ChatLookup::Missing | ChatLookup::NotFound => return Ok(no_target),
                            }
                        };
                        if cmd_idx == rest.len() {
                            return Ok(no_rule);
                        }
                        if rest.len() > cmd_idx + 1 {
                            return Ok(invalid_args);
                        }
                        let cmd = normalize_command(rest[cmd_idx], ctx.settings);
                        if cmd.is_empty() {
                            return Ok(no_rule);
                        }
                        (ResolvedTarget::Chat(c), cmd)
                    }
                    "sgroup" => {
                        let Some(&group_name) = rest.first() else {
                            return Ok(no_target);
                        };
                        if !next.access.groups.contains_key(group_name) {
                            return Ok(sgroup_not_found(ctx.settings, group_name));
                        }
                        if rest.len() < 2 {
                            return Ok(no_rule);
                        }
                        if rest.len() > 2 {
                            return Ok(invalid_args);
                        }
                        let cmd = normalize_command(rest[1], ctx.settings);
                        if cmd.is_empty() {
                            return Ok(no_rule);
                        }
                        (ResolvedTarget::Group(group_name.into()), cmd)
                    }
                    _ => return Ok(no_target),
                }
            };

            let target = resolved.to_target();
            if let Some(existing) = next.access.rules.iter().find(|r| {
                r.is_active(ts) && r.target == target && (cmd.is_empty() || r.command == cmd)
            }) {
                match &mut resolved {
                    ResolvedTarget::User(u) => {
                        if u.name == u.id.to_string() && !existing.entity_name.is_empty() {
                            u.name = existing.entity_name.clone();
                        }
                        if !existing.entity_url.is_empty() {
                            u.url = existing.entity_url.clone();
                        }
                    }
                    ResolvedTarget::Chat(c) => {
                        if c.name == c.id.to_string() && !existing.entity_name.is_empty() {
                            c.name = existing.entity_name.clone();
                        }
                        if c.url.is_empty() && !existing.entity_url.is_empty() {
                            c.url = existing.entity_url.clone();
                        }
                    }
                    ResolvedTarget::Group(_) => {}
                }
            }

            let matched_active = next
                .access
                .rules
                .iter()
                .filter(|r| {
                    r.is_active(ts) && r.target == target && (cmd.is_empty() || r.command == cmd)
                })
                .count();
            next.access.prune_expired(ts);
            if matched_active == 0 {
                return Ok(no_rules);
            }
            next.access
                .rules
                .retain(|r| r.target != target || (!cmd.is_empty() && r.command != cmd));
            if let Target::User(id) = target {
                prune_prefix_if_unused(&mut next, id);
            }
            if ctx.cmd == "tsecclr" {
                resolved.format_cleared_rules()
            } else {
                resolved.format_removed_rule(&cmd)
            }
        }
        _ => return Ok(invalid_args),
    };

    ctx.settings.replace(next)?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_settings() -> Settings {
        serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#).unwrap()
    }

    #[test]
    fn group_permissions() {
        let mut s = test_settings();
        s.access.groups.insert("test".into(), BTreeSet::from([123]));
        s.access.rules.push(Rule {
            target: Target::Group("test".into()),
            command: "ping".into(),
            expires: now() + duration("1h").unwrap(),
            entity_name: "test".into(),
            entity_url: String::new(),
        });
        assert!(s.access.allowed(123, 1, "ping", &s));
        assert!(!s.access.allowed(456, 1, "ping", &s));
        s.access.blocked.insert(123);
        assert!(!s.access.allowed(123, 1, "ping", &s));
        s.access.blocked.clear();
        s.access.rules[0].expires = 1;
        assert!(!s.access.allowed(123, 1, "ping", &s));
        assert!(!shareable("loadmod", &s));
    }

    #[test]
    fn legacy_settings_json_deserializes() {
        let raw = r#"{
            "prefix": ".",
            "aliases": {},
            "blocked": [],
            "access": {
                "operators": [42],
                "inline": true,
                "inline_commands": ["extcmd"],
                "groups": {"mods": [7]},
                "blocked": [99],
                "rules": [
                    {"target": {"User": 7}, "command": "ping", "expires": 0}
                ]
            }
        }"#;
        let mut s: Settings = serde_json::from_str(raw).unwrap();
        s.external.insert("extcmd".into());
        assert!(s.access.inline_allowed(42, "extcmd"));
        assert!(!s.access.inline_allowed(99, "extcmd"));
        assert!(s.access.has_personal_access(42));
        assert!(s.access.has_personal_access(7));
        assert!(s.access.direct(7, "ping"));
        assert!(!s.access.empty());
        assert!(s.access.allowed(7, -100, "ping", &s));
    }

    #[test]
    fn duration_parsing_and_formatting() {
        assert_eq!(duration(""), Some(0));
        assert_eq!(duration("forever"), Some(0));
        assert_eq!(duration("навсегда"), Some(0));
        assert_eq!(duration("10s"), Some(10));
        assert_eq!(duration("5m"), Some(300));
        assert_eq!(duration("2h"), Some(7_200));
        assert_eq!(duration("1d"), Some(86_400));
        assert_eq!(duration("1w"), Some(604_800));
        assert_eq!(duration("1H30M"), Some(5_400));
        assert_eq!(duration("45"), Some(45));
        assert_eq!(duration("0"), None);
        assert_eq!(duration("0s"), None);
        assert_eq!(duration("1d0s"), None);
        assert_eq!(duration("-5m"), None);
        assert_eq!(duration("10x"), None);
        assert_eq!(duration("10с"), None);
        assert_eq!(duration("abc"), None);
        assert_eq!(duration("99999999999999999999w"), None);

        assert_eq!(format_duration(0), "навсегда");
        assert_eq!(format_duration(1), "1 секунда");
        assert_eq!(format_duration(2), "2 секунды");
        assert_eq!(format_duration(10), "10 секунд");
        assert_eq!(format_duration(60), "1 минута");
        assert_eq!(format_duration(300), "5 минут");
        assert_eq!(format_duration(7_200), "2 часа");
        assert_eq!(format_duration(5_400), "1 час 30 минут");
        assert_eq!(format_duration(86_400), "1 день");
        assert_eq!(format_duration(604_800), "1 неделя");
        assert_eq!(format_duration(691_200), "1 неделя 1 день");

        assert_eq!(format_duration_for(0), "навсегда");
        assert_eq!(format_duration_for(1), "на 1 секунду");
        assert_eq!(format_duration_for(60), "на 1 минуту");
        assert_eq!(format_duration_for(604_800), "на 1 неделю");
        assert_eq!(format_duration_for(7_200), "на 2 часа");
    }

    #[test]
    fn user_tokens_and_owneradd_args() {
        assert_eq!(parse_user_token(""), UserToken::Empty);
        assert_eq!(parse_user_token("12345"), UserToken::UserId(12345));
        assert_eq!(parse_user_token("0"), UserToken::NonUserId(0));
        assert_eq!(parse_user_token("-100123"), UserToken::NonUserId(-100123));
        assert_eq!(parse_user_token("@alice"), UserToken::Username("alice"));
        assert_eq!(
            parse_user_token("alice_99"),
            UserToken::Username("alice_99")
        );
        assert_eq!(parse_user_token("@"), UserToken::Invalid);
        assert_eq!(parse_user_token("@1bad"), UserToken::Invalid);
        assert_eq!(parse_user_token("bad!user"), UserToken::Invalid);

        assert!(is_explicit_target_token("@alice"));
        assert!(is_explicit_target_token("12345"));
        assert!(is_explicit_target_token("-100123"));
        assert!(!is_explicit_target_token("@"));
        assert!(!is_explicit_target_token("ping"));

        assert_eq!(
            parse_owneradd_args("-f -p ! @alice -p ?"),
            Ok(OwnerAddArgs {
                force: true,
                nonick: false,
                prefixes: vec!["!", "?"],
                target: Some("@alice"),
            })
        );
        assert_eq!(
            parse_owneradd_args("@bob --force --nonick"),
            Ok(OwnerAddArgs {
                force: true,
                nonick: true,
                prefixes: vec![],
                target: Some("@bob"),
            })
        );
        assert!(parse_owneradd_args("-p").is_err());
        assert!(parse_owneradd_args("-p -f 123").is_err());
        assert!(parse_owneradd_args("@a @b").is_err());

        assert!(validate_prefixes(&["!", "?"], false));
        assert!(!validate_prefixes(&["s"], false));
        assert!(!validate_prefixes(&["!!"], false));
        assert!(validate_prefixes(&["!!"], true));
        assert!(!validate_prefixes(&[""], true));
    }

    #[test]
    fn tsec_filtering_and_html_formatting() {
        let mut s = test_settings();
        let ts = 1_000_000u64;
        s.access.groups.insert("mods".into(), BTreeSet::from([10]));
        s.access.remember(10, "Alice <Admin>");
        s.access.rules.push(Rule {
            target: Target::User(10),
            command: "ping".into(),
            expires: ts + 7_200,
            entity_name: "Alice <Admin>".into(),
            entity_url: "https://t.me/alice".into(),
        });
        s.access.rules.push(Rule {
            target: Target::Chat(-100500),
            command: "uptime".into(),
            expires: 0,
            entity_name: "Dev & Chat".into(),
            entity_url: String::new(),
        });
        s.access.rules.push(Rule {
            target: Target::Group("mods".into()),
            command: "id".into(),
            expires: ts + 300,
            entity_name: "mods".into(),
            entity_url: String::new(),
        });
        // Expired rule must not appear
        s.access.rules.push(Rule {
            target: Target::User(10),
            command: "version".into(),
            expires: ts - 1,
            entity_name: "Alice <Admin>".into(),
            entity_url: String::new(),
        });

        let all = s.access.format_rules_at(&RuleFilter::All, ts, &s);
        assert!(all.contains("Alice &lt;Admin&gt;"));
        assert!(all.contains("2 часа"));
        assert!(all.contains("Dev &amp; Chat"));
        assert!(all.contains("навсегда"));
        assert!(all.contains("5 минут"));
        assert!(!all.contains("version"));
        assert!(all.contains("<blockquote expandable>"));
        // Chats listed before users, users before groups
        assert!(all.find("Dev &amp; Chat").unwrap() < all.find("Alice &lt;Admin&gt;").unwrap());
        assert!(all.find("Alice &lt;Admin&gt;").unwrap() < all.find("mods").unwrap());

        let only_user = s
            .access
            .format_rules_at(&RuleFilter::Exact(Target::User(10)), ts, &s);
        assert!(only_user.contains("ping"));
        assert!(!only_user.contains("uptime"));
        assert!(!only_user.contains("mods"));

        let empty_user = s
            .access
            .format_rules_at(&RuleFilter::Exact(Target::User(999)), ts, &s);
        assert!(empty_user.contains("Нет таргетированных правил безопасности"));

        let sgroup_html = s.access.format_sgroup_at("mods", ts, &s).unwrap();
        assert!(sgroup_html.contains("Alice &lt;Admin&gt;"));
        assert!(sgroup_html.contains("<code>id</code>"));
        assert!(sgroup_html.contains("осталось 5 минут"));

        let sgroups_html = s.access.format_sgroups_at(ts, &s);
        assert!(sgroups_html.contains("<code>mods</code>"));
        assert!(sgroups_html.contains("<b>1 пользовател(-ей)</b>"));
        assert!(sgroups_html.contains("<b>1 правил(-о)</b>"));

        // Verify rich HTML parser handles all tags cleanly
        let (plain, entities) = crate::rich::parse(&all);
        assert!(plain.contains("Alice <Admin>"));
        assert!(plain.contains("Dev & Chat"));
        assert!(!entities.is_empty());
    }

    #[test]
    fn ownerlist_and_security_formatting() {
        let mut s = test_settings();
        s.access.operators.insert(200);
        s.access.remember(200, "Bob <Op>");
        s.personal_prefixes.insert(200, vec!["!".into()]);
        let owners = s.access.format_ownerlist(100, "Main & Owner", &s);
        assert!(owners.contains("tg://user?id=100"));
        assert!(owners.contains("Main &amp; Owner"));
        assert!(owners.contains("tg://user?id=200"));
        assert!(owners.contains("Bob &lt;Op&gt;"));
        assert!(owners.contains("<code>!</code>"));

        let sec_ping = s.access.format_security_at("ping", 1_000, &s);
        assert!(sec_ping.contains("<code>.ping</code>"));
        assert!(sec_ping.contains("Операторы:"));

        let sec_sys = s.access.format_security_at("loadmod", 1_000, &s);
        assert!(sec_sys.contains("Только владелец"));

        let sec_unknown = s.access.format_security_at("no_such_cmd", 1_000, &s);
        assert!(sec_unknown.contains("не найдена"));

        // fmt_pos must not re-expand placeholder characters inside substituted values
        assert_eq!(fmt_pos("a {} b {}", &["{}", "X"]), "a {} b X");
        assert!(valid_group_name("mods123"));
        assert!(valid_group_name("Модеры"));
        assert!(!valid_group_name("bad name"));
        assert!(!valid_group_name("bad-name"));
        assert!(!valid_group_name(""));

        assert_eq!(normalize_command(".Ping", &s), "ping");
        assert_eq!(normalize_command("@ExtCmd", &s), "extcmd");
        assert_eq!(safe_url("tg://user?id=42"), Some("tg://user?id=42"));
        assert_eq!(
            safe_url("https://t.me/alice_1"),
            Some("https://t.me/alice_1")
        );
        assert_eq!(safe_url(""), None);
        assert_eq!(safe_url("tg://user?id=-5"), None);
        assert_eq!(safe_url("https://evil.example/x"), None);
        assert_eq!(safe_url("javascript:alert(1)"), None);
    }

    #[test]
    fn resolved_target_messages_and_category_filters() {
        let mut s = test_settings();
        let ts = 2_000_000u64;
        s.access.rules.push(Rule {
            target: Target::User(1),
            command: "ping".into(),
            expires: ts + 60,
            entity_name: "U1".into(),
            entity_url: "tg://user?id=1".into(),
        });
        s.access.rules.push(Rule {
            target: Target::Chat(-1001),
            command: "uptime".into(),
            expires: 0,
            entity_name: "C1".into(),
            entity_url: String::new(),
        });
        s.access.rules.push(Rule {
            target: Target::Group("grp".into()),
            command: "id".into(),
            expires: ts + 604_800,
            entity_name: "grp".into(),
            entity_url: String::new(),
        });

        let users = s.access.format_rules_at(&RuleFilter::Users, ts, &s);
        assert!(users.contains("U1") && !users.contains("C1") && !users.contains("grp"));
        let chats = s.access.format_rules_at(&RuleFilter::Chats, ts, &s);
        assert!(chats.contains("C1") && !chats.contains("U1") && !chats.contains("grp"));
        let groups = s.access.format_rules_at(&RuleFilter::Groups, ts, &s);
        assert!(groups.contains("grp") && groups.contains("1 неделя") && !groups.contains("U1"));

        let user_t = ResolvedTarget::User(ResolvedUser {
            id: 42,
            name: "A & B".into(),
            url: "tg://user?id=42".into(),
        });
        let added_u = user_t.format_added("ping", 300);
        assert!(added_u.contains("<a href=\"tg://user?id=42\">A &amp; B</a>"));
        assert!(added_u.contains("на 5 минут"));

        let chat_t = ResolvedTarget::Chat(ResolvedChat {
            id: -1001,
            name: "Private <Chat>".into(),
            url: String::new(),
        });
        let added_c = chat_t.format_added("uptime", 0);
        assert!(!added_c.contains("href="));
        assert!(added_c.contains("<code>Private &lt;Chat&gt;</code>"));
        assert!(added_c.contains("навсегда"));

        let group_t = ResolvedTarget::Group("mods".into());
        let rm_g = group_t.format_removed_rule("ping");
        assert!(!rm_g.contains("href="));
        assert!(rm_g.contains("<code>mods</code>"));
        assert!(rm_g.contains("<code>ping</code>"));
        let clr_g = group_t.format_cleared_rules();
        assert!(!clr_g.contains("href="));
        assert!(clr_g.contains("<code>mods</code>"));
        assert!(crate::rich::plain(&added_u).contains("A & B"));
        assert!(crate::rich::plain(&added_c).contains("Private <Chat>"));
    }

    #[test]
    fn owneradd_nonick_flag_and_confirm_cmd() {
        let parsed = parse_owneradd_args("-n -p ! 42").unwrap();
        assert_eq!(
            owneradd_confirm_cmd(".", &parsed, 42),
            ".owneradd -f -n -p ! 42"
        );
        let parsed_plain = parse_owneradd_args("42").unwrap();
        assert_eq!(
            owneradd_confirm_cmd(".", &parsed_plain, 42),
            ".owneradd -f 42"
        );

        let mut s = test_settings();
        s.ui.grep = true;
        s.ui.repos.push("https://example.org/repo".into());
        assert!(!s.ui.untagged(42, -1001, "ping"));
        add_nonick_user(&mut s.ui, 42);
        assert!(s.ui.untagged(42, -1001, "ping"));
        // Idempotent and preserves other Preferences fields
        add_nonick_user(&mut s.ui, 42);
        assert!(s.ui.untagged(42, -1001, "ping"));
        assert!(s.ui.grep);
        assert_eq!(s.ui.repos, vec!["https://example.org/repo"]);
    }
}
