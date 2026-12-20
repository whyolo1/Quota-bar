//! 本地设置。API key 只存进 Windows 凭据管理器，不写入任何文件。
use crate::gfx::wide;
use std::path::PathBuf;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Security::Credentials::*;
use windows::Win32::System::Registry::*;

const KEY_TARGET: PCWSTR = w!("quota-bar/deepseek-api-key");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("QuotaBar");

fn config_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join(".quota-bar").join("config.json"))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub show_used: bool,
    /// 代理保护。只有文件里明确写着 false 才关闭；缺失或损坏一律视为开启。
    pub proxy_guard: bool,
}

fn parse_settings(bytes: &[u8]) -> Settings {
    let v = serde_json::from_slice::<serde_json::Value>(bytes).unwrap_or_default();
    Settings {
        show_used: v["show_used"].as_bool().unwrap_or(false),
        proxy_guard: v["proxy_guard"].as_bool().unwrap_or(true),
    }
}

fn settings_json(s: Settings) -> String {
    serde_json::json!({ "show_used": s.show_used, "proxy_guard": s.proxy_guard }).to_string()
}

pub fn load_settings() -> Settings {
    parse_settings(&config_path().and_then(|p| std::fs::read(p).ok()).unwrap_or_default())
}

pub fn save_settings(s: Settings) {
    if let Some(path) = config_path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, settings_json(s));
    }
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 512 && key.bytes().all(|b| b.is_ascii_graphic())
}

/// 先读凭据管理器，再读环境变量 DEEPSEEK_API_KEY。
pub fn deepseek_key() -> Option<String> {
    saved_key()
        .or_else(|| std::env::var("DEEPSEEK_API_KEY").ok().map(|k| k.trim().to_string()))
        .filter(|k| valid_key(k))
}

pub fn saved_key() -> Option<String> {
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(KEY_TARGET, CRED_TYPE_GENERIC, 0, &mut cred).ok()?;
        let c = &*cred;
        let bytes = if c.CredentialBlob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
        };
        CredFree(cred as *const _);
        String::from_utf8(bytes).ok()
    }
}

pub fn save_key(key: &str) -> windows::core::Result<()> {
    unsafe {
        let mut blob = key.as_bytes().to_vec();
        let mut user = wide("deepseek");
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(KEY_TARGET.as_ptr() as *mut u16),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        CredWriteW(&cred, 0)
    }
}

pub fn delete_key() {
    unsafe {
        let _ = CredDeleteW(KEY_TARGET, CRED_TYPE_GENERIC, 0);
    }
}

pub fn read_dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut value = 0u32;
        let mut size = 4u32;
        (RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        ) == ERROR_SUCCESS)
            .then_some(value)
    }
}

fn exe_command() -> Option<String> {
    Some(format!("\"{}\"", std::env::current_exe().ok()?.display()))
}

pub fn autostart_enabled() -> bool {
    unsafe {
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        );
        if status != ERROR_SUCCESS {
            return false;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..len])) == exe_command()
    }
}

pub fn set_autostart(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
        } else if let Some(cmd) = exe_command() {
            let data = wide(&cmd);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_NAME,
                REG_SZ.0,
                Some(data.as_ptr() as *const _),
                (data.len() * 2) as u32,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_defaults_on() {
        for text in ["", "{", "null", "{}", r#"{"show_used":true}"#, r#"{"proxy_guard":"false"}"#] {
            assert!(parse_settings(text.as_bytes()).proxy_guard, "{text}");
        }
        for proxy_guard in [true, false] {
            let s = Settings { show_used: true, proxy_guard };
            assert_eq!(parse_settings(settings_json(s).as_bytes()), s);
        }
    }
}
