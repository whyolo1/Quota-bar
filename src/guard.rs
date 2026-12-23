//! 代理保护：除 DeepSeek 外，只有确认流量会进入 Mihomo 隧道时才允许联网。
//! 判断全部在本机完成；任何一步拿不准都按「未开启」处理。
use crate::model::Kind;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_NETWORK_UNREACHABLE, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::*;

pub const BLOCKED: &str = "未检测到 Mihomo 代理，已暂停查询。开启代理后会自动恢复。";

/// 默认开启；用户可在菜单里关闭。
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

/// 保护开启且隧道已断开。
pub fn tunnel_lost() -> bool {
    enabled() && !tunnel_up()
}

/// 国内服务，不需要代理。其他主机一律受保护。
const DIRECT_HOSTS: [&str; 1] = ["api.deepseek.com"];

/// agy 自己联网时访问的主机。
pub const AGY_HOSTS: [&str; 2] = ["daily-cloudcode-pa.googleapis.com", "oauth2.googleapis.com"];

/// Claude 命令行刷新登录时访问的主机。
pub const CLAUDE_CLI_HOSTS: [&str; 2] = ["api.anthropic.com", "platform.claude.com"];

fn is_tunnel_name(alias: &str, description: &str) -> bool {
    // 仅调试版：从文件读取网卡名，运行中改成不存在的名字即可模拟代理断开。
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("QUOTA_BAR_TEST_TUNNEL") {
        return std::fs::read_to_string(file).is_ok_and(|name| alias == name.trim());
    }
    let (alias, description) = (alias.to_lowercase(), description.to_lowercase());
    alias.contains("mihomo") || description.contains("mihomo") || description.contains("meta tunnel")
}

fn is_tunnel(row: &MIB_IF_ROW2) -> bool {
    let text = |s: &[u16]| {
        String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
    };
    row.OperStatus == IfOperStatusUp && is_tunnel_name(&text(&row.Alias), &text(&row.Description))
}

/// 隧道网卡是否存在且已启用。不产生任何网络流量。
fn tunnel_up() -> bool {
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table) != ERROR_SUCCESS || table.is_null() {
            return false;
        }
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let up = rows.iter().any(is_tunnel);
        FreeMibTable(table as *const _);
        up
    }
}

#[derive(PartialEq, Debug)]
enum Route {
    Tunnel,
    Other,
    Unreachable,
}

/// 系统会把发往 `addr` 的连接交给哪块网卡。只查路由表，不发包。
fn route(addr: &SocketAddr) -> Route {
    unsafe {
        let mut index = 0u32;
        let status = match addr {
            SocketAddr::V4(a) => {
                let mut s = SOCKADDR_IN { sin_family: AF_INET, ..Default::default() };
                s.sin_addr.S_un.S_addr = u32::from_ne_bytes(a.ip().octets());
                GetBestInterfaceEx(&s as *const _ as *const SOCKADDR, &mut index)
            }
            SocketAddr::V6(a) => {
                let mut s = SOCKADDR_IN6 { sin6_family: AF_INET6, ..Default::default() };
                s.sin6_addr.u.Byte = a.ip().octets();
                GetBestInterfaceEx(&s as *const _ as *const SOCKADDR, &mut index)
            }
        };
        if status == ERROR_NETWORK_UNREACHABLE.0 {
            return Route::Unreachable;
        }
        let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
        if status == 0 && GetIfEntry2(&mut row) == ERROR_SUCCESS && is_tunnel(&row) {
            Route::Tunnel
        } else {
            Route::Other
        }
    }
}

/// 至少一个地址走隧道，且没有任何地址（含 IPv6）会绕过隧道。
fn all_tunneled(routes: &[Route]) -> bool {
    routes.contains(&Route::Tunnel) && !routes.contains(&Route::Other)
}

/// 该主机当前是否受保护。受保护的请求必须直接进入隧道，不能再经过其他代理，
/// 否则检查的路由就不是实际连接的路由。
pub fn protects(host: &str) -> bool {
    enabled() && !DIRECT_HOSTS.contains(&host)
}

pub fn host_allowed(host: &str) -> bool {
    if !protects(host) {
        return true;
    }
    // 先看网卡：代理没开时连域名查询都不发。
    if !tunnel_up() {
        return false;
    }
    let Ok(addrs) = (host, 443).to_socket_addrs() else { return false };
    all_tunneled(&addrs.map(|a| route(&a)).collect::<Vec<_>>())
}

pub fn allowed(kind: Kind) -> bool {
    match kind {
        Kind::Codex => host_allowed("chatgpt.com"),
        Kind::Claude => host_allowed("api.anthropic.com"),
        Kind::Antigravity => AGY_HOSTS.iter().all(|h| host_allowed(h)),
        Kind::DeepSeek => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_tunnel_name("Mihomo", "Meta Tunnel"));
        assert!(is_tunnel_name("Meta", "Meta Tunnel"));
        assert!(!is_tunnel_name("Tailscale", "Tailscale Tunnel"));
        assert!(!is_tunnel_name("WLAN", "Wi-Fi 6 PCIe Adapter"));
    }

    #[test]
    fn any_bypass_blocks() {
        use Route::*;
        assert!(all_tunneled(&[Tunnel]));
        assert!(all_tunneled(&[Tunnel, Unreachable]));
        assert!(!all_tunneled(&[Tunnel, Other]));
        assert!(!all_tunneled(&[Other]));
        assert!(!all_tunneled(&[Unreachable]));
        assert!(!all_tunneled(&[]));
    }

    #[test]
    fn loopback_is_not_the_tunnel() {
        assert_ne!(route(&"127.0.0.1:443".parse().unwrap()), Route::Tunnel);
        assert_ne!(route(&"[::1]:443".parse().unwrap()), Route::Tunnel);
        assert!(!host_allowed("localhost"));
        assert!(host_allowed("api.deepseek.com"));
    }
}
