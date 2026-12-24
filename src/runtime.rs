use std::{
    collections::VecDeque,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[allow(dead_code)]
pub const LOG_DEBUG: u16 = 10;
pub const LOG_INFO: u16 = 20;
#[allow(dead_code)]
pub const LOG_WARNING: u16 = 30;
pub const LOG_ERROR: u16 = 40;
#[allow(dead_code)]
pub const LOG_CRITICAL: u16 = 50;
const MAX_LOG_ENTRIES: usize = 200;

fn log_level_name(level: u16) -> &'static str {
    match level {
        50.. => "CRITICAL",
        40..=49 => "ERROR",
        30..=39 => "WARNING",
        20..=29 => "INFO",
        10..=19 => "DEBUG",
        _ => "NOTSET",
    }
}

fn utc_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

pub(crate) fn redact_log(text: &str) -> String {
    static REDACT: OnceLock<regex::Regex> = OnceLock::new();
    let re = REDACT.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:https?://[^/\s@]+:[^@\s]+@|\b(?:bot)?\d{6,}:[\w-]{24,}|\bauthorization\s*[:=]\s*(?:(?:bearer|basic)\s+)?\S+|\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}|[?&][\w-]*(?:key|token|secret|pass(?:word|wd)?|auth|sig(?:nature)?)=[^&\s#]+|\b(?:token|bot_token|access_token|refresh_token|password|passwd|secret|api_hash|api_key|apikey)\s*[:=]\s*[^\s,&;]+)",
        )
        .unwrap()
    });
    re.replace_all(text, "[REDACTED]").into_owned()
}

pub enum RestartTarget {
    Chat(grammers_session::types::PeerRef, i32),
    Inline(String),
    Native(grammers_client::tl::enums::InputBotInlineMessageId),
}
pub struct Restart {
    pub target: RestartTarget,
    pub started: std::time::Instant,
    pub secure: bool,
    pub modules: usize,
}

pub struct GridGame {
    pub created: std::time::Instant,
    pub plugin_id: String,
    pub ai: bool,
    pub owner_id: i64,
    pub owner_name: String,
    pub opponent: Option<(i64, String)>,
    pub board: [u8; 9],
    pub turn_x: bool,
    pub owner_is_x: bool,
    pub started: bool,
}

pub struct Pager {
    pub created: std::time::Instant,
    pub pages: Vec<String>,
    pub prev_label: String,
    pub next_label: String,
    pub close_label: String,
}

pub struct PluginForm {
    pub expires: std::time::Instant,
    pub plugin_id: String,
    pub generation: std::sync::Arc<()>,
    pub revision: u32,
    pub data: serde_json::Value,
    pub origin: Option<FormOrigin>,
}

pub struct FormOrigin {
    pub message: grammers_client::message::Message,
    pub peer: grammers_session::types::PeerRef,
    pub reply: Option<crate::plugin_host::ReplyInfo>,
    pub links: bool,
}

#[derive(Default)]
pub struct Runtime {
    pub rich_response: Option<String>,
    pub views: std::collections::BTreeMap<String, (std::time::Instant, String)>,
    pub games: std::collections::BTreeMap<String, GridGame>,
    pub pagers: std::collections::BTreeMap<String, Pager>,
    pub forms: std::collections::BTreeMap<String, PluginForm>,
    pub switch_profile: Option<String>,
    pub setup_inline: Option<String>,
    pub base: std::path::PathBuf,
    pub suspended_until: Option<std::time::Instant>,
    pub unprotected_until: Option<std::time::Instant>,
    pub stop: bool,
    pub reload_binary: bool,
    pub plugins: crate::plugins::Plugins,
    pub bot: Option<grammers_session::types::PeerRef>,
    pub module_error: Option<String>,
    recent: VecDeque<Duration>,
    pub log: VecDeque<(u16, String)>,
    pub log_menu: Option<(String, std::time::Instant, grammers_session::types::PeerRef)>,
    pub restart: bool,
    pub notice: Option<Restart>,
    pub skipped: u64,
}
impl Runtime {
    pub fn accept(&mut self, now: Duration) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|&t| now - t >= Duration::from_secs(10))
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= 10 {
            self.skipped += 1;
            return false;
        }
        self.recent.push_back(now);
        true
    }
    pub fn record_entry(&mut self, level: u16, text: &str) {
        while self.log.len() >= MAX_LOG_ENTRIES {
            self.log.pop_front();
        }
        let clean: String = redact_log(text.trim_end()).chars().take(2000).collect();
        self.log.push_back((
            level,
            format!("[{} UTC] {} {clean}", utc_hms(), log_level_name(level)),
        ));
    }
    pub fn record(&mut self, name: &str, success: bool) {
        if matches!(name, "logs" | "clearlogs") {
            return;
        }
        let (level, status) = if success {
            (LOG_INFO, "OK")
        } else {
            (LOG_ERROR, "ERR")
        };
        self.record_entry(level, &format!("{status} {name}"));
    }
}
#[test]
fn window_expires() {
    let mut rt = Runtime::default();
    for _ in 0..10 {
        assert!(rt.accept(Duration::ZERO))
    }
    assert!(!rt.accept(Duration::from_secs(9)));
    assert!(rt.accept(Duration::from_secs(10)));
}

#[test]
fn log_ring_and_redaction() {
    let mut rt = Runtime::default();
    rt.record("ping", true);
    rt.record("loadmod", false);
    rt.record("logs", true);
    assert_eq!(rt.log.len(), 2);
    assert_eq!(rt.log[0].0, LOG_INFO);
    assert!(rt.log[0].1.contains("UTC] INFO OK ping"));
    assert_eq!(rt.log[1].0, LOG_ERROR);
    assert!(rt.log[1].1.contains("UTC] ERROR ERR loadmod"));

    rt.record_entry(
        LOG_CRITICAL,
        "fail token=secret123 password: mypass https://api.telegram.org/bot123456:ABCDEFGHIJKLMNOPQRSTUVWXYZ12/getMe https://x.test/a?api_key=k999&ok=1 Authorization: Bearer jwt_secret_token",
    );
    let (lvl, msg) = rt.log.back().unwrap();
    assert_eq!(*lvl, LOG_CRITICAL);
    assert!(msg.contains("CRITICAL"));
    for leak in [
        "secret123",
        "mypass",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ12",
        "k999",
        "jwt_secret_token",
    ] {
        assert!(!msg.contains(leak), "leaked {leak} in {msg}");
    }
    assert!(msg.contains("&ok=1"));

    for i in 0..250 {
        rt.record_entry(LOG_DEBUG, &format!("entry {i}"));
    }
    assert_eq!(rt.log.len(), MAX_LOG_ENTRIES);
    assert!(rt.log.front().unwrap().1.contains("entry 50"));
    assert!(rt.log.back().unwrap().1.contains("entry 249"));
}
