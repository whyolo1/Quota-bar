//! 基于 WinHTTP 的最小 HTTPS GET，自动遵循系统代理。
use std::ffi::c_void;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
    pub retry_after: Option<u64>,
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

const MAX_BODY: usize = 1024 * 1024;

fn handle(raw: *mut c_void) -> Result<Handle, String> {
    if raw.is_null() {
        Err(format!("网络请求失败：{}", windows::core::Error::from_win32().message()))
    } else {
        Ok(Handle(raw))
    }
}

fn net_err(e: windows::core::Error) -> String {
    // WinHTTP 错误码 12002 = 超时，12007 = 域名解析失败，12029 = 无法连接
    match (e.code().0 as u32) & 0xFFFF {
        12002 => "网络请求超时".into(),
        12007 => "域名解析失败，请检查网络".into(),
        12029 | 12030 => "无法连接服务器，请检查网络或代理".into(),
        12175 => "TLS 安全连接失败".into(),
        code => format!("网络请求失败（WinHTTP {code}）"),
    }
}

pub fn get(host: &str, path: &str, headers: &[(&str, &str)]) -> Result<Response, String> {
    // 放在唯一的联网入口：无论从哪里调用，都要先过代理保护。
    let protected = crate::guard::protects(host);
    if protected && !crate::guard::host_allowed(host) {
        return Err(crate::guard::BLOCKED.into());
    }
    unsafe {
        let proxy = std::env::var("HTTPS_PROXY")
            .or_else(|_| std::env::var("https_proxy"))
            .ok()
            .map(|p| p.trim().trim_start_matches("http://").trim_end_matches('/').to_string())
            .filter(|p| !p.is_empty() && !p.contains("://"));
        let agent = HSTRING::from(concat!("quota-bar/", env!("CARGO_PKG_VERSION")));
        let session = handle(match &proxy {
            // 忽略环境变量和系统代理，保证走的就是刚检查过的隧道路由。
            _ if protected => WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            Some(p) => WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                &HSTRING::from(p.as_str()),
                PCWSTR::null(),
                0,
            ),
            None => WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
        })?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 15_000).map_err(net_err)?;
        let conn = handle(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0))?;
        let req = handle(WinHttpOpenRequest(
            conn.0,
            &HSTRING::from("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        // 带令牌的请求绝不跟随重定向。
        WinHttpSetOption(
            Some(req.0 as *const c_void),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_REDIRECTS.to_ne_bytes()),
        )
        .map_err(net_err)?;
        let mut text = String::from("Accept: application/json\r\n");
        for (k, v) in headers {
            if v.chars().any(|c| c.is_control()) {
                return Err("凭据包含非法字符".into());
            }
            text.push_str(&format!("{k}: {v}\r\n"));
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&wide), None, 0, 0, 0).map_err(net_err)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(net_err)?;

        let number = |query: u32| -> Option<u32> {
            let mut value = 0u32;
            let mut size = 4u32;
            WinHttpQueryHeaders(
                req.0,
                query | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut value as *mut u32 as *mut c_void),
                &mut size,
                std::ptr::null_mut(),
            )
            .ok()
            .map(|_| value)
        };
        let status = number(WINHTTP_QUERY_STATUS_CODE).ok_or("服务器返回了无效响应")?;
        let retry_after = number(WINHTTP_QUERY_RETRY_AFTER).map(u64::from);

        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read)
                .map_err(net_err)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
            if body.len() > MAX_BODY {
                return Err("响应内容过大".into());
            }
        }
        Ok(Response { status, body, retry_after })
    }
}
