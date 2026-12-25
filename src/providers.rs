//! 四家额度的读取。接口与解析规则参考 stablyai/orca（MIT）的 src/main/rate-limits/providers。
//! 只读取各 CLI 已有的登录信息，从不自己刷新或改写（那会使 CLI 的登录失效）；
//! Claude 令牌过期时，由官方 claude 命令行自己刷新。
use crate::{config, guard, http, model::*};
use serde_json::Value;
use std::io::Read;
use std::os::windows::{io::AsRawHandle, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::*;

#[derive(Debug, Default)]
pub struct Failure {
    pub message: String,
    pub needs_key: bool,
    pub retry_after: Option<u64>,
}

impl<T: Into<String>> From<T> for Failure {
    fn from(message: T) -> Self {
        Failure { message: message.into(), ..Default::default() }
    }
}

pub type Fetched = Result<Snapshot, Failure>;

pub fn fetch(kind: Kind) -> Fetched {
    match kind {
        Kind::Codex => codex(),
        Kind::Claude => claude(),
        Kind::Antigravity => antigravity(),
        Kind::DeepSeek => deepseek(),
    }
}

fn home() -> Result<PathBuf, Failure> {
    Ok(std::env::var_os("USERPROFILE").map(PathBuf::from).ok_or("找不到用户目录")?)
}

fn read_json(path: &Path, missing: &str) -> Result<Value, Failure> {
    let bytes = std::fs::read(path).map_err(|_| missing)?;
    Ok(serde_json::from_slice(&bytes).map_err(|_| {
        // 只给文件名：完整路径含 Windows 用户名。
        format!("无法解析 {}", path.file_name().unwrap_or_default().to_string_lossy())
    })?)
}

fn check(resp: http::Response, unauthorized: &str) -> Result<Value, Failure> {
    match resp.status {
        200 => Ok(serde_json::from_slice(&resp.body).map_err(|_| "服务器返回了无法识别的内容")?),
        401 | 403 => Err(unauthorized.into()),
        429 => Err(Failure {
            message: "查询过于频繁，稍后自动重试".into(),
            retry_after: Some(resp.retry_after.unwrap_or(300).clamp(60, 3600)),
            ..Default::default()
        }),
        s => Err(format!("服务器返回 HTTP {s}").into()),
    }
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

// ---------- Codex ----------

fn codex() -> Fetched {
    let dir = match std::env::var_os("CODEX_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => home()?.join(".codex"),
    };
    let auth = read_json(&dir.join("auth.json"), "未登录 Codex，请先运行 codex login")?;
    let token = auth["tokens"]["access_token"]
        .as_str()
        .ok_or("Codex 未使用 ChatGPT 账号登录，没有套餐额度")?;
    let bearer = format!("Bearer {token}");
    let mut headers = vec![("Authorization", bearer.as_str())];
    if let Some(id) = auth["tokens"]["account_id"].as_str() {
        headers.push(("ChatGPT-Account-Id", id));
    }
    let resp = http::get("chatgpt.com", "/backend-api/wham/usage", &headers)?;
    let mut snapshot = parse_codex(&check(resp, "登录已过期，运行一次 codex 即可恢复")?)?;
    // 有卡时再查到期时间；这一步失败不影响额度显示。只读，绝不调用使用重置卡的接口。
    if snapshot.reset_cards.count > 0 {
        let path = "/backend-api/wham/rate-limit-reset-credits";
        if let Some(v) = http::get("chatgpt.com", path, &headers)
            .ok()
            .filter(|r| r.status == 200)
            .and_then(|r| serde_json::from_slice(&r.body).ok())
        {
            snapshot.reset_cards.expires_at = card_expiry(&v, now());
        }
    }
    Ok(snapshot)
}

/// 可用的重置卡里最早的到期时间。
fn card_expiry(v: &Value, t: i64) -> Option<i64> {
    let cards = v["credits"].as_array()?.iter();
    cards
        .filter(|c| c["status"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("available")))
        .filter_map(|c| {
            let at = &c["expires_at"];
            at.as_i64().or_else(|| at.as_str().and_then(parse_rfc3339))
        })
        .filter(|at| *at > t)
        .min()
}

fn parse_codex(v: &Value) -> Fetched {
    let plan = v["plan_type"].as_str().ok_or("Codex 返回了无法识别的内容")?;
    let mut windows = Vec::new();
    for (key, fallback) in [("primary_window", 300u32), ("secondary_window", 10080)] {
        let w = &v["rate_limit"][key];
        let Some(used) = w["used_percent"].as_f64() else { continue };
        let minutes = match w["limit_window_seconds"].as_f64() {
            Some(s) if s > 0.0 => (s / 60.0).ceil() as u32,
            _ => fallback,
        };
        // 旧版窗口长度会差 1 分钟，归一化。
        let minutes =
            [300u32, 10080].into_iter().find(|m| minutes.abs_diff(*m) <= 1).unwrap_or(minutes);
        windows.push(Window {
            group: String::new(),
            minutes,
            used,
            resets_at: w["reset_at"].as_i64().filter(|t| *t > 0),
        });
    }
    if windows.is_empty() {
        let limit = &v["spend_control"]["individual_limit"];
        if let Some(left) = limit["remaining_percent"].as_f64() {
            windows.push(Window {
                group: String::new(),
                minutes: 43200,
                used: 100.0 - left,
                resets_at: limit["reset_at"].as_i64().filter(|t| *t > 0),
            });
        }
    }
    if windows.is_empty() {
        return Err("当前 Codex 套餐没有返回额度窗口".into());
    }
    windows.sort_by_key(|w| w.minutes);
    let count = v["rate_limit_reset_credits"]["available_count"].as_f64().unwrap_or(0.0) as u32;
    let reset_cards = ResetCards { count, expires_at: None };
    Ok(Snapshot { plan: Some(title_case(plan)), windows, reset_cards, ..Default::default() })
}

// ---------- Claude ----------

fn claude() -> Fetched {
    let dir = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => home()?.join(".claude"),
    };
    let path = dir.join(".credentials.json");
    let read = || read_json(&path, "未登录 Claude Code，请先运行 claude");
    let mut file = read()?;
    if login_state(&file["claudeAiOauth"], now()) == Login::Renewable {
        renew_claude()?;
        file = read()?;
    }
    let oauth = &file["claudeAiOauth"];
    let token = oauth["accessToken"].as_str().ok_or("Claude Code 未使用订阅账号登录")?;
    match login_state(oauth, now()) {
        Login::Valid => {}
        Login::Renewable => return Err(EXPIRED.into()),
        Login::Ended => return Err("登录已到期，请运行 claude auth login".into()),
    }
    let resp = http::get(
        "api.anthropic.com",
        "/api/oauth/usage",
        &[
            ("Authorization", &format!("Bearer {token}")),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
    )?;
    parse_claude(&check(resp, EXPIRED)?, oauth["subscriptionType"].as_str())
}

const EXPIRED: &str = "登录已过期，运行一次 claude 即可恢复";

#[derive(PartialEq, Debug)]
enum Login {
    Valid,
    /// 访问令牌过期，但整个登录还有效，命令行可以自动续期。
    Renewable,
    /// 整个登录已到期，只能由用户重新登录。
    Ended,
}

fn login_state(oauth: &Value, t: i64) -> Login {
    let past = |key: &str| oauth[key].as_i64().is_some_and(|ms| ms / 1000 <= t);
    if !past("expiresAt") {
        Login::Valid
    } else if past("refreshTokenExpiresAt") || oauth["refreshToken"].as_str().is_none() {
        Login::Ended
    } else {
        Login::Renewable
    }
}

/// `claude -p /usage` 只查额度、不调用模型，从此版本起实测可用。
/// 更旧的版本可能把它当成提示词并消耗额度，必须先查版本。
const MIN_CLAUDE: [u32; 3] = [2, 1, 351];

/// 两次尝试刷新登录的最短间隔（秒），避免失败时反复启动命令行。
const RENEW_GAP: i64 = 600;

fn claude_candidates() -> Vec<PathBuf> {
    let mut all = Vec::new();
    if let Ok(home) = home() {
        all.push(home.join(".local\\bin\\claude.exe"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
            all.extend(["claude.exe", "claude.cmd"].map(|name| dir.join(name)));
        }
    }
    existing(all)
}

/// 让官方命令行刷新它自己的登录。安全模式不加载用户的 hooks、插件和 MCP；不启用工具，不留会话记录。
fn renew_claude() -> Result<(), Failure> {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let t = now();
    if t - LAST.load(Ordering::Relaxed) < RENEW_GAP {
        return Err(EXPIRED.into());
    }
    for exe in claude_candidates() {
        let version = match run_cli(Cli::Claude, &exe, &["--version"], 10) {
            Ok(out) if out.contains("Claude Code") => parse_version(&out),
            Err(f) if f.message == guard::BLOCKED => return Err(f),
            _ => None,
        };
        if version.is_some_and(|v| v >= MIN_CLAUDE) {
            LAST.store(t, Ordering::Relaxed);
            let args = ["-p", "/usage", "--safe-mode", "--no-session-persistence", "--tools", ""];
            // 输出不用；是否成功由调用方重新读取登录文件来判断。
            return run_cli(Cli::Claude, &exe, &args, 60).map(|_| ());
        }
    }
    LAST.store(t, Ordering::Relaxed);
    Err(EXPIRED.into())
}

fn parse_claude(v: &Value, plan: Option<&str>) -> Fetched {
    let mut windows = Vec::new();
    for (key, minutes) in [("five_hour", 300), ("seven_day", 10080)] {
        if let Some(used) = v[key]["utilization"].as_f64() {
            windows.push(Window {
                group: String::new(),
                minutes,
                used,
                resets_at: v[key]["resets_at"].as_str().and_then(parse_rfc3339),
            });
        }
    }
    // 个别套餐对某个模型另设每周上限。
    for limit in v["limits"].as_array().into_iter().flatten() {
        if limit["kind"] == "weekly_scoped" {
            if let (Some(used), Some(model)) =
                (limit["percent"].as_f64(), limit["scope"]["model"]["display_name"].as_str())
            {
                windows.push(Window {
                    group: model.to_string(),
                    minutes: 10080,
                    used,
                    resets_at: limit["resets_at"].as_str().and_then(parse_rfc3339),
                });
            }
        }
    }
    if windows.is_empty() {
        return Err("当前 Claude 账号没有返回额度窗口".into());
    }
    Ok(Snapshot { plan: plan.map(title_case), windows, ..Default::default() })
}

// ---------- Antigravity ----------

/// `agy usage` 从 1.5.22 起才有；更旧的版本会把它当成提示词并消耗额度，必须先查版本。
const MIN_AGY: [u32; 3] = [1, 5, 22];

fn agy_candidates() -> Vec<PathBuf> {
    let mut all = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        all.push(PathBuf::from(local).join("agy\\bin\\agy.exe"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        all.extend(
            std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join("agy.exe")),
        );
    }
    existing(all)
}

/// 只留存在的文件，去重并保持顺序。
fn existing(all: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = Vec::new();
    for p in all {
        if p.is_file() && !list.contains(&p) {
            list.push(p);
        }
    }
    list
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    text.split_whitespace().find_map(|word| {
        let mut parts = word.trim_start_matches('v').split('.').map(|p| {
            p.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u32>().ok()
        });
        Some([parts.next()??, parts.next()??, parts.next()??])
    })
}

fn antigravity() -> Fetched {
    let candidates = agy_candidates();
    if candidates.is_empty() {
        return Err("未找到 agy 命令行工具".into());
    }
    // 机器上可能同时有新旧两份 agy，取第一份够新的。
    let mut too_old = None;
    for exe in candidates {
        match run_cli(Cli::Agy, &exe, &["--version"], 10).ok().and_then(|o| parse_version(&o)) {
            Some(v) if v >= MIN_AGY => {
                let args = ["usage", "--output-format", "json"];
                return parse_agy(&run_cli(Cli::Agy, &exe, &args, 40)?);
            }
            Some(v) => too_old = Some(v),
            None => {}
        }
    }
    Err(match too_old {
        Some([a, b, c]) => {
            format!("agy {a}.{b}.{c} 版本过旧，请运行 agy update 升级到 1.5.22 以上").into()
        }
        None => "无法读取 agy 的版本号".into(),
    })
}

struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Cli {
    Agy,
    Claude,
}

impl Cli {
    fn name(self) -> &'static str {
        match self {
            Cli::Agy => "agy",
            Cli::Claude => "claude",
        }
    }
    fn hosts(self) -> &'static [&'static str] {
        match self {
            Cli::Agy => &guard::AGY_HOSTS,
            Cli::Claude => &guard::CLAUDE_CLI_HOSTS,
        }
    }
}

/// 在独立的作业对象里后台运行命令行工具：结束或超时后，它顺带拉起的子进程一并清理。
fn run_cli(cli: Cli, exe: &Path, args: &[&str], timeout_secs: u64) -> Result<String, Failure> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !cli.hosts().iter().all(|h| guard::host_allowed(h)) {
        return Err(guard::BLOCKED.into());
    }
    let job = unsafe { Job(CreateJobObjectW(None, None).map_err(|e| e.message())?) };
    let mut command = Command::new(exe);
    if guard::enabled() {
        // 与 http.rs 一致：直接走已检查的隧道。Windows 环境变量名不区分大小写。
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            command.env_remove(name);
        }
    }
    match cli {
        Cli::Agy => {
            command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        }
        Cli::Claude => {
            // 只用登录文件里的订阅账号，不受 API key、自定义地址等环境变量影响。
            for (name, _) in std::env::vars_os() {
                let upper = name.to_string_lossy().to_uppercase();
                let ours = upper.starts_with("CLAUDE") || upper.starts_with("ANTHROPIC");
                if ours && upper != "CLAUDE_CONFIG_DIR" {
                    command.env_remove(&name);
                }
            }
            command.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        }
    }
    let name = cli.name();
    let mut child = command
        .args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("无法启动 {name}：{e}"))?;
    unsafe {
        let _ = AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()));
    }
    let stdout = child.stdout.take().ok_or("无法读取命令行输出")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.take(512 * 1024).read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut blocked = false;
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            // 命令行工具自己联网，运行期间隧道一断就立刻结束它。
            Ok(None) if guard::tunnel_lost() => {
                blocked = true;
                break false;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => break false,
        }
    };
    if !finished {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(job); // 结束残留子进程，管道随之关闭，读取线程才能返回
    let out = reader.join().unwrap_or_default();
    if blocked {
        return Err(guard::BLOCKED.into());
    }
    if !finished {
        return Err(format!("{name} 运行超时").into());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn parse_agy(stdout: &str) -> Fetched {
    let mut failed = false;
    for line in stdout.lines().map(str::trim).filter(|l| l.starts_with('{')) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["status"] == "ERROR" {
            failed = true;
        }
        if v["status"] != "SUCCESS" || v["command"]["name"] != "usage" {
            continue;
        }
        let mut windows = Vec::new();
        for group in v["command"]["data"]["groups"].as_array().into_iter().flatten() {
            let name = agy_group(group["name"].as_str().unwrap_or_default());
            let mut pool = Vec::new();
            for b in group["buckets"].as_array().into_iter().flatten() {
                // disabled 表示不计量，画成满额会误导。
                if b["disabled"] == true {
                    continue;
                }
                let Some(left) = b["remaining_fraction"].as_f64() else { continue };
                pool.push(Window {
                    group: name.clone(),
                    minutes: match b["window"].as_str() {
                        Some("5h") => 300,
                        Some("weekly") => 10080,
                        _ => 0,
                    },
                    used: ((1.0 - left) * 100.0).clamp(0.0, 100.0),
                    resets_at: b["reset_time"].as_str().and_then(parse_rfc3339).filter(|t| *t > 0),
                });
            }
            pool.sort_by_key(|w| w.minutes);
            windows.append(&mut pool);
        }
        if windows.is_empty() {
            return Err("agy 没有返回额度数据".into());
        }
        return Ok(Snapshot { windows, ..Default::default() });
    }
    // 不转述 agy 的原始报错，其中可能有账号邮箱。
    Err(if failed {
        "agy 查询失败，请在终端运行 agy usage 查看原因".into()
    } else {
        "agy 未返回额度，请确认已登录（agy login）".into()
    })
}

fn agy_group(name: &str) -> String {
    let lower = name.to_lowercase();
    if lower.starts_with("gemini") {
        "Gemini".into()
    } else if lower.contains("claude") && lower.contains("gpt") {
        "Claude/GPT".into()
    } else {
        name.trim_end_matches(" models").trim_end_matches(" Models").to_string()
    }
}

// ---------- DeepSeek ----------

fn deepseek() -> Fetched {
    let key = config::deepseek_key().ok_or_else(|| Failure {
        message: "尚未设置 DeepSeek API key".into(),
        needs_key: true,
        retry_after: None,
    })?;
    let resp = http::get(
        "api.deepseek.com",
        "/user/balance",
        &[("Authorization", &format!("Bearer {key}"))],
    )?;
    parse_deepseek(&check(resp, "DeepSeek 拒绝了这个 API key，请重新设置")?)
}

fn parse_deepseek(v: &Value) -> Fetched {
    let amount =
        |x: &Value| x.as_str().and_then(|s| s.parse::<f64>().ok()).filter(|n| n.is_finite());
    let available = v["is_available"].as_bool().ok_or("DeepSeek 返回了无法识别的内容")?;
    let mut balances = Vec::new();
    for row in v["balance_infos"].as_array().into_iter().flatten() {
        balances.push(Balance {
            currency: row["currency"].as_str().ok_or("DeepSeek 余额缺少币种")?.to_uppercase(),
            total: amount(&row["total_balance"]).ok_or("DeepSeek 余额格式异常")?,
            granted: amount(&row["granted_balance"]).unwrap_or(0.0),
            topped_up: amount(&row["topped_up_balance"]).unwrap_or(0.0),
        });
    }
    if balances.is_empty() {
        return Err("DeepSeek 没有返回余额".into());
    }
    balances.sort_by_key(|b| (b.currency != "CNY", b.currency.clone()));
    Ok(Snapshot { balances, unavailable: !available, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_windows() {
        let s = parse_codex(&json!({"plan_type":"plus","rate_limit":{
            "primary_window":{"used_percent":20,"limit_window_seconds":18000,"reset_at":1893489600},
            "secondary_window":{"used_percent":10,"limit_window_seconds":604800,"reset_at":1894000000}}}))
        .unwrap();
        assert_eq!(s.plan.as_deref(), Some("Plus"));
        assert_eq!((s.windows[0].minutes, s.windows[0].used), (300, 20.0));
        assert_eq!((s.windows[1].minutes, s.windows[1].resets_at), (10080, Some(1894000000)));
        // 只有周窗口且放在 primary 时，按时长而不是按位置识别
        let s = parse_codex(&json!({"plan_type":"pro","rate_limit":{"primary_window":
            {"used_percent":1,"limit_window_seconds":604800}}}))
        .unwrap();
        assert_eq!(s.windows[0].short_label(), "周");
        assert!(parse_codex(&json!({"error":"x"})).is_err());
    }

    #[test]
    fn codex_reset_cards() {
        let usage = |cards: Value| {
            let v = json!({"plan_type":"plus","rate_limit_reset_credits":cards,
                "rate_limit":{"primary_window":{"used_percent":20}}});
            parse_codex(&v).unwrap().reset_cards.count
        };
        assert_eq!(usage(json!({"available_count":2})), 2);
        assert_eq!(usage(json!({"available_count":0})), 0);
        assert_eq!(usage(json!({"available_count":-1})), 0);
        assert_eq!(usage(Value::Null), 0);

        // 跳过已使用的、已过期的和没有到期时间的，取最早一张
        let v = json!({"credits":[
            {"status":"available","expires_at":"2030-01-02T00:00:00Z"},
            {"status":"AVAILABLE","expires_at":"2030-01-01T00:00:00Z"},
            {"status":"redeemed","expires_at":"2029-01-01T00:00:00Z"},
            {"status":"available","expires_at":"2020-01-01T00:00:00Z"},
            {"status":"available","expires_at":null}]});
        assert_eq!(card_expiry(&v, 1_800_000_000), Some(1893456000));
        assert_eq!(card_expiry(&json!({"credits":[]}), 0), None);
        assert_eq!(card_expiry(&json!({}), 0), None);
    }

    #[test]
    fn claude_login_states() {
        let login = |v: Value| login_state(&v, 1000);
        let (past, future) = (999_000, 2_000_000);
        assert_eq!(login(json!({"expiresAt":future,"refreshToken":"x"})), Login::Valid);
        assert_eq!(login(json!({"expiresAt":past,"refreshToken":"x"})), Login::Renewable);
        let v = json!({"expiresAt":past,"refreshToken":"x","refreshTokenExpiresAt":future});
        assert_eq!(login(v), Login::Renewable);
        let v = json!({"expiresAt":past,"refreshToken":"x","refreshTokenExpiresAt":past});
        assert_eq!(login(v), Login::Ended);
        assert_eq!(login(json!({"expiresAt":past})), Login::Ended);
    }

    #[test]
    fn claude_windows() {
        let s = parse_claude(
            &json!({"five_hour":{"utilization":30.0,"resets_at":"2030-01-01T09:20:00+00:00"},
                "seven_day":{"utilization":10.0,"resets_at":null},
                "limits":[{"kind":"session","percent":30}]}),
            Some("pro"),
        )
        .unwrap();
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.windows[0].resets_at, Some(1893489600));
        assert_eq!(s.tightest().unwrap().minutes, 300);
        assert!(parse_claude(&json!({"five_hour":null}), None).is_err());
    }

    #[test]
    fn agy_envelope() {
        let reply = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":0.02,"reset_time":"2030-01-01T09:45:54Z"},
                {"window":"5h","remaining_fraction":1}]},
            {"name":"Claude and GPT models","buckets":[
                {"window":"weekly","remaining_fraction":1},
                {"window":"5h","disabled":true,"remaining_fraction":1}]}]}}});
        let s = parse_agy(&format!("some log line\n{reply}\n")).unwrap();
        let labels: Vec<_> = s.windows.iter().map(Window::long_label).collect();
        assert_eq!(labels, ["Gemini · 5h", "Gemini · 每周", "Claude/GPT · 每周"]);
        assert_eq!(displayed_percent(s.windows[1].used, false), 2);
        let err = parse_agy(r#"{"status":"ERROR","error":"someone@example.com not signed in"}"#).unwrap_err();
        assert!(err.message.contains("agy usage") && !err.message.contains('@'));
        assert!(parse_agy("").is_err());
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("1.6.1\r\n"), Some([1, 6, 1]));
        assert_eq!(parse_version("agy version v1.5.22-beta"), Some([1, 5, 22]));
        assert_eq!(parse_version("nope"), None);
        assert!([1, 1, 15] < MIN_AGY && [1, 6, 0] >= MIN_AGY);
    }

    #[test]
    fn deepseek_balance() {
        let row = |c: &str, t: &str, g: &str, p: &str| {
            json!({"currency":c,"total_balance":t,"granted_balance":g,"topped_up_balance":p})
        };
        let s = parse_deepseek(&json!({"is_available":true,"balance_infos":[
            row("USD", "1.00", "0.00", "1.00"), row("CNY", "110.00", "10.00", "100.00")]}))
        .unwrap();
        assert_eq!((s.balances[0].currency.as_str(), s.balances[0].total), ("CNY", 110.0));
        assert!(!s.unavailable);
        assert!(parse_deepseek(&json!({"is_available":true,"balance_infos":[]})).is_err());
    }
}
