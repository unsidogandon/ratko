use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
};

use crate::modules::known;
use crate::rich::escape;
const FILE: &str = ".ratko/settings.json";
fn switch_key(c: char) -> char {
    const RU: &str = "ёйцукенгшщзхъфывапролджэячсмитьбю.Ё\"№;%:?ЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ,";
    const EN: &str = "`qwertyuiop[]asdfghjkl;'zxcvbnm,./~@#$%^&QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?";
    static KEYS: std::sync::LazyLock<BTreeMap<char, char>> = std::sync::LazyLock::new(|| {
        RU.chars()
            .zip(EN.chars())
            .chain(EN.chars().zip(RU.chars()))
            .collect()
    });
    KEYS.get(&c).copied().unwrap_or(c)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub ui: crate::modules::Preferences,
    #[serde(default)]
    pub access: crate::modules::Access,
    #[serde(default)]
    pub backup_hours: u8,
    #[serde(default)]
    pub last_backup: u64,
    #[serde(default)]
    pub backup_prompt: Option<i64>,
    pub prefix: String,
    #[serde(default)]
    pub prefix_aliases: Vec<String>,
    #[serde(default)]
    pub personal_prefixes: BTreeMap<i64, Vec<String>>,
    pub(crate) aliases: BTreeMap<String, String>,
    #[serde(skip)]
    pub external: BTreeSet<String>,
    #[serde(skip)]
    pub defaults: BTreeMap<String, String>,
    blocked: BTreeSet<String>,
    #[serde(default)]
    pub disabled: BTreeSet<String>,
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

impl Settings {
    pub fn reset(&mut self) -> io::Result<()> {
        let next = serde_json::from_str(r#"{"prefix":".","aliases":{},"blocked":[]}"#)?;
        self.replace(next)
    }
    pub fn load() -> io::Result<Self> {
        match fs::read(FILE) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self {
                ui: Default::default(),
                access: Default::default(),
                backup_hours: 0,
                last_backup: 0,
                backup_prompt: None,
                prefix: ".".into(),
                prefix_aliases: Default::default(),
                personal_prefixes: Default::default(),
                aliases: BTreeMap::new(),
                external: BTreeSet::new(),
                defaults: BTreeMap::new(),
                blocked: BTreeSet::new(),
                disabled: BTreeSet::new(),
                hidden: BTreeSet::new(),
                options: BTreeMap::new(),
            }),
            Err(e) => Err(e),
        }
    }
    pub fn prefixes(&self, user: Option<i64>) -> impl Iterator<Item = &str> {
        let personal = user
            .and_then(|id| self.personal_prefixes.get(&id))
            .filter(|v| !v.is_empty());
        personal
            .into_iter()
            .flatten()
            .chain(
                std::iter::once(&self.prefix)
                    .chain(&self.prefix_aliases)
                    .filter(move |_| personal.is_none()),
            )
            .map(String::as_str)
    }
    pub fn strip_prefix<'a>(&self, text: &'a str, user: Option<i64>) -> Option<&'a str> {
        self.prefixes(user)
            .filter(|p| !p.is_empty() && text.starts_with(p))
            .max_by_key(|p| p.len())
            .and_then(|p| text.strip_prefix(p))
    }
    pub fn command_line<'a>(
        &self,
        text: &'a str,
        user: Option<i64>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        if let Some(line) = self.strip_prefix(text, user) {
            return Some(std::borrow::Cow::Borrowed(line));
        }
        let first = text.chars().next()?;
        let rest = self
            .prefixes(user)
            .filter(|p| p.chars().next().map(switch_key) == Some(first))
            .filter_map(|p| text.strip_prefix(&p.chars().map(switch_key).collect::<String>()))
            .min_by_key(|rest| rest.len())?;
        Some(std::borrow::Cow::Owned(
            rest.chars().map(switch_key).collect(),
        ))
    }
    pub fn valid_prefixes(&self) -> bool {
        self.prefixes(None)
            .chain(
                self.personal_prefixes
                    .values()
                    .flatten()
                    .map(String::as_str),
            )
            .all(|p| {
                !p.is_empty() && !p.contains(char::is_control) && !p.contains(char::is_whitespace)
            })
    }
    pub fn parse_command(&self, line: &str) -> Option<(String, String)> {
        let (name, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let name = name.to_lowercase();
        let target = self.aliases.get(&name).unwrap_or(&name);
        let (cmd, fixed) = target
            .split_once(char::is_whitespace)
            .unwrap_or((target, ""));
        (known(cmd) || self.external.contains(cmd))
            .then(|| (cmd.into(), format!("{fixed} {}", args.trim()).trim().into()))
    }
    pub fn blocked(&self, chat: &str) -> bool {
        self.blocked.contains(chat)
    }
    pub fn module_blocked(&self, chat: &str, module: &str) -> bool {
        self.blocked.contains(&format!("{chat}.{module}"))
    }
    pub fn run(&mut self, cmd: &str, args: &str, chat: String) -> io::Result<String> {
        let mut next = self.clone();
        let answer = match cmd {
            "addalias" => match next.add_aliases(args) {
                Ok(text) => text,
                Err(text) => return Ok(text),
            },
            "delalias" => {
                if matches!(args, "-c" | "--clear") {
                    next.aliases.clear();
                    self.label("settings.aliases_cleared", "👍 Все алиасы удалены")
                        .into()
                } else {
                    next.remove_aliases(args)
                }
            }
            "blacklist" => {
                next.blocked.insert(chat.clone());
                self.label("settings.blacklisted", "🚫 {}")
                    .replace("{}", &escape(&chat))
            }
            "unblacklist" => {
                next.blocked.remove(&chat);
                self.label("settings.unblacklisted", "✅ {}")
                    .replace("{}", &escape(&chat))
            }
            _ => unreachable!(),
        };
        self.replace(next)?;
        Ok(answer)
    }
    pub fn replace(&mut self, mut next: Self) -> io::Result<()> {
        next.external = self.external.clone();
        next.defaults = self.defaults.clone();
        Self::write(&next, FILE)?;
        *self = next;
        Ok(())
    }
    pub fn write(&self, path: &str) -> io::Result<()> {
        let tmp = format!("{path}.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, path)
    }
}

impl Settings {
    fn remove_aliases(&mut self, args: &str) -> String {
        let mut seen = BTreeSet::new();
        let mut removed = Vec::new();
        let mut result = Vec::new();
        for name in args.split([',', '\n']).map(|a| a.trim().to_lowercase()) {
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            if self.aliases.remove(&name).is_some() {
                removed.push(escape(&name))
            } else {
                result.push(
                    self.label("settings.no_alias", "🚫 {}")
                        .replace("{}", &escape(&name)),
                )
            }
        }
        if seen.is_empty() {
            return self.label("settings.delalias_args", "Укажи алиас").into();
        }
        if removed.len() == 1 && result.is_empty() {
            return self
                .label("settings.alias_removed", "👍 {}")
                .replace("{}", &removed[0]);
        }
        if !removed.is_empty() {
            result.insert(
                0,
                self.label("settings.aliases_removed", "👍 {aliases}")
                    .replace("{count}", &removed.len().to_string())
                    .replace("{aliases}", &removed.join(", ")),
            )
        }
        result.join("\n\n")
    }
    fn add_aliases(&mut self, args: &str) -> Result<String, String> {
        let invalid = || {
            self.label("settings.alias_args", "Укажи алиас и команду")
                .to_owned()
        };
        let mut entries = BTreeMap::<String, String>::new();
        let mut added = Vec::new();
        let mut result = Vec::new();
        for line in args.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let mut parts = line.split_whitespace().peekable();
            let mut aliases = String::new();
            while let Some(word) = parts.next() {
                aliases.push_str(word);
                if !word.ends_with(',') && !parts.peek().is_some_and(|s| s.starts_with(',')) {
                    break;
                }
            }
            let command = parts.next().ok_or_else(invalid)?.to_lowercase();
            if !known(&command) && !self.external.contains(&command) {
                return Err(self
                    .label("settings.no_command", "🚫 {}")
                    .replace("{}", &escape(&command)));
            }
            let target = std::iter::once(command.as_str())
                .chain(parts)
                .collect::<Vec<_>>()
                .join(" ");
            let mut names = Vec::new();
            for alias in aliases.to_lowercase().split(',') {
                if known(alias) || self.external.contains(alias) || alias.is_empty() {
                    return Err(invalid());
                }
                if let Some(existing) = self.aliases.get(alias).or_else(|| entries.get(alias)) {
                    result.push(
                        self.label("settings.alias_exists", "{alias}: {command}")
                            .replace("{alias}", &escape(alias))
                            .replace("{command}", &escape(existing)),
                    );
                    continue;
                }
                names.push(escape(alias));
                entries.insert(alias.into(), target.clone());
            }
            if !names.is_empty() {
                added.push(
                    self.label("settings.aliases_created_line", "{aliases} — {command}")
                        .replace("{aliases}", &names.join(", "))
                        .replace("{command}", &escape(&target)),
                )
            }
        }
        if entries.is_empty() && result.is_empty() {
            return Err(invalid());
        }
        if entries.len() == 1 && result.is_empty() {
            result.push(
                self.label("settings.alias_created", "👍 {}")
                    .replace("{}", &escape(entries.keys().next().unwrap())),
            );
        } else if !entries.is_empty() {
            result.insert(
                0,
                self.label("settings.aliases_created", "{aliases}")
                    .replace("{count}", &entries.len().to_string())
                    .replace("{aliases}", &added.join("\n")),
            );
        }
        self.aliases.extend(entries);
        Ok(result.join("\n\n"))
    }
}

#[test]
fn custom_prefix_and_alias() {
    let mut state = Settings {
        ui: Default::default(),
        access: Default::default(),
        backup_hours: 0,
        last_backup: 0,
        backup_prompt: None,
        prefix: "!".into(),
        prefix_aliases: vec!["!!".into(), "☃️".into()],
        personal_prefixes: BTreeMap::from([(123, vec!["~".into()])]),
        aliases: Default::default(),
        external: BTreeSet::new(),
        defaults: BTreeMap::new(),
        blocked: BTreeSet::new(),
        disabled: BTreeSet::new(),
        hidden: BTreeSet::new(),
        options: BTreeMap::new(),
    };
    state.add_aliases("п, пинг ping\nангл tr en Hello").unwrap();
    assert_eq!(
        state.parse_command(state.strip_prefix("!П  тест", None).unwrap()),
        Some(("ping".into(), "тест".into()))
    );
    assert_eq!(
        state.parse_command(state.strip_prefix("!!англ World", None).unwrap()),
        Some(("tr".into(), "en Hello World".into()))
    );
    assert!(state.add_aliases("x ping\nт unknown").is_err());
    assert!(!state.aliases.contains_key("x"));
    state.add_aliases("п, y info\ny ping").unwrap();
    assert_eq!(state.aliases["п"], "ping");
    assert_eq!(state.aliases["y"], "info");
    state.remove_aliases("y,Y,missing");
    assert!(!state.aliases.contains_key("y"));
    assert!(state.strip_prefix(".ping", None).is_none());
    assert!(state.parse_command("pingpong").is_none());
    assert_eq!(state.strip_prefix("☃️ping", None), Some("ping"));
    assert_eq!(state.strip_prefix("~ping", Some(123)), Some("ping"));
    assert_eq!(state.strip_prefix("!ping", Some(123)), None);
    assert_eq!(state.strip_prefix("!ping", Some(456)), Some("ping"));
    state.prefix = ".".into();
    assert_eq!(state.command_line("юзштп", None).as_deref(), Some("ping"));
    assert_eq!(
        state.command_line(".tr Привет", None).as_deref(),
        Some("tr Привет")
    );
    assert!(state.command_line("юзштп", Some(123)).is_none());
}
