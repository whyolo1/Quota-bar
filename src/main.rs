#![windows_subsystem = "windows"]
//! 常驻 Windows 任务栏左侧的 AI 编程助手额度条。

mod app;
mod config;
mod gfx;
mod guard;
mod http;
mod keydialog;
mod model;
mod providers;
mod view;
mod worker;

use model::*;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// `quota-bar --check`：查询一次并打印结果，用于排查问题（不含任何凭据）。
fn check() {
    let jobs = Kind::ALL.map(|k| (k, std::thread::spawn(move || providers::fetch(k))));
    for (kind, job) in jobs {
        println!("[{}]", kind.name());
        match job.join() {
            Ok(Ok(s)) => {
                for w in &s.windows {
                    let reset = w.resets_at.map_or(String::new(), |t| reset_text(t, now()));
                    println!("  {}: 剩余 {}% {reset}", w.long_label(), displayed_percent(w.used, false));
                }
                if s.reset_cards.count > 0 {
                    let expiry = s.reset_cards.expires_at.map_or(String::new(), |t| expiry_text(t, now()));
                    println!("  重置卡: {} 张 {expiry}", s.reset_cards.count);
                }
                for b in &s.balances {
                    println!("  余额: {}", money(b.total, &b.currency));
                }
            }
            Ok(Err(f)) => println!("  失败: {}", f.message),
            Err(_) => println!("  内部错误"),
        }
    }
}

fn main() {
    // 必须先于任何查询。
    guard::set_enabled(config::load_settings().proxy_guard);
    if std::env::args().any(|a| a == "--check") {
        return check();
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _mutex = CreateMutexW(None, true, w!("Local\\QuotaBarSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // 已在运行：让现有实例打开面板。
            if let Ok(hwnd) = FindWindowW(app::CONTROLLER_CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(hwnd, app::WM_APP_SHOW, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if let Err(e) = app::run() {
            let text = gfx::wide(&format!("启动失败：{}", e.message()));
            MessageBoxW(None, windows::core::PCWSTR(text.as_ptr()), w!("Quota Bar"), MB_ICONERROR);
        }
    }
}
