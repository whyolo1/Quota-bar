//! 各家额度的统一数据结构，以及时间、数字的显示格式。
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Codex,
    Claude,
    Antigravity,
    DeepSeek,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Codex, Kind::Claude, Kind::Antigravity, Kind::DeepSeek];
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Codex => "Codex",
            Kind::Claude => "Claude",
            Kind::Antigravity => "Antigravity",
            Kind::DeepSeek => "DeepSeek",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    /// agy 的额度池，如 "Gemini"；单池服务为空。
    pub group: String,
    pub minutes: u32,
    pub used: f64,
    pub resets_at: Option<i64>,
}

impl Window {
    pub fn short_label(&self) -> String {
        match self.minutes {
            300 => "5h".into(),
            10080 => "周".into(),
            43200 => "月".into(),
            0 => "额度".into(),
            m if m % 1440 == 0 => format!("{}天", m / 1440),
            m if m % 60 == 0 => format!("{}h", m / 60),
            m => format!("{m}分"),
        }
    }
    pub fn long_label(&self) -> String {
        let window = match self.minutes {
            10080 => "每周".into(),
            43200 => "每月".into(),
            _ => self.short_label(),
        };
        if self.group.is_empty() { window } else { format!("{} · {}", self.group, window) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Balance {
    pub currency: String,
    pub total: f64,
    pub granted: f64,
    pub topped_up: f64,
}

pub fn money(amount: f64, currency: &str) -> String {
    match currency {
        "CNY" => format!("¥{amount:.2}"),
        "USD" => format!("${amount:.2}"),
        other => format!("{amount:.2} {other}"),
    }
}

/// Codex 的额度重置卡：可手动使用，立即重置额度。本程序只显示，不使用。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResetCards {
    pub count: u32,
    /// 最早到期的一张。
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    pub balances: Vec<Balance>,
    pub reset_cards: ResetCards,
    /// DeepSeek 账户当前是否可调用 API。
    pub unavailable: bool,
}

impl Snapshot {
    pub fn tightest(&self) -> Option<&Window> {
        self.windows.iter().max_by(|a, b| a.used.total_cmp(&b.used))
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub snapshot: Option<Snapshot>,
    pub updated_at: i64,
    pub error: Option<String>,
    pub needs_key: bool,
    /// 代理未开启，查询已暂停。
    pub blocked: bool,
    pub fetching: bool,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn displayed_percent(used: f64, show_used: bool) -> u32 {
    let used = used.clamp(0.0, 100.0).round() as u32;
    if show_used { used } else { 100 - used }
}

pub fn reset_text(resets_at: i64, now: i64) -> String {
    until_text(resets_at, now, "重置")
}

/// 超过一天只显示天数：精确到小时没有意义，列表里也放不下。
pub fn expiry_text(expires_at: i64, now: i64) -> String {
    match (expires_at - now) / 86400 {
        days @ 1.. => format!("{days}天后到期"),
        _ => until_text(expires_at, now, "到期"),
    }
}

fn until_text(at: i64, now: i64, event: &str) -> String {
    let secs = at - now;
    if secs <= 0 {
        return format!("即将{event}");
    }
    // 向上取整到分钟，避免显示「0分钟后」。
    let mins = (secs + 59) / 60;
    let (d, h, m) = (mins / 1440, mins / 60 % 24, mins % 60);
    let span = match (d, h, m) {
        (0, 0, m) => format!("{m}分钟"),
        (0, h, 0) => format!("{h}小时"),
        (0, h, m) => format!("{h}小时 {m}分钟"),
        (d, 0, _) => format!("{d}天"),
        (d, h, _) => format!("{d}天 {h}小时"),
    };
    format!("{span}后{event}")
}

pub fn ago_text(then: i64, now: i64) -> String {
    match (now - then).max(0) {
        0..=59 => "刚刚更新".into(),
        s @ 60..=3599 => format!("{} 分钟前更新", s / 60),
        s @ 3600..=86399 => format!("{} 小时前更新", s / 3600),
        s => format!("{} 天前更新", s / 86400),
    }
}

/// RFC 3339 时间 → Unix 秒。
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || !s.is_ascii() {
        return None;
    }
    let n = |from: usize, to: usize| s.get(from..to)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let rest = s[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.as_bytes().first()? {
        b'Z' | b'z' => 0,
        sign @ (b'+' | b'-') => {
            let v = rest.get(1..3)?.parse::<i64>().ok()? * 3600
                + rest.get(4..6)?.parse::<i64>().ok()? * 60;
            if *sign == b'+' { v } else { -v }
        }
        _ => return None,
    };
    // days_from_civil（Howard Hinnant）
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + se - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2030-01-01T09:20:00+00:00"), Some(1893489600));
        assert_eq!(parse_rfc3339("2030-01-01T17:20:00.123456+08:00"), Some(1893489600));
        assert_eq!(parse_rfc3339("2024-02-29T00:00:00Z"), Some(1709164800));
        assert_eq!(parse_rfc3339("garbage"), None);
    }

    #[test]
    fn texts() {
        assert_eq!(reset_text(1000, 1000), "即将重置");
        assert_eq!(reset_text(1001, 1000), "1分钟后重置");
        assert_eq!(reset_text(4 * 3600 + 15 * 60, 0), "4小时 15分钟后重置");
        assert_eq!(reset_text(11 * 86400 + 18 * 3600, 0), "11天 18小时后重置");
        assert_eq!(expiry_text(3 * 86400 + 7200, 0), "3天后到期");
        assert_eq!(expiry_text(5 * 3600, 0), "5小时后到期");
        assert_eq!(expiry_text(0, 0), "即将到期");
        assert_eq!(displayed_percent(70.4, false), 30);
        assert_eq!(displayed_percent(70.4, true), 70);
        assert_eq!(money(12.5, "CNY"), "¥12.50");
    }
}
