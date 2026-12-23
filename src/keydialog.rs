//! 输入 DeepSeek API key 的小窗口。
use crate::config;
use std::cell::Cell;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::EM_SETCUEBANNER;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("QuotaBarKeyDialog");
const ID_SAVE: i32 = 1; // IDOK：回车触发
const ID_CANCEL: i32 = 2; // IDCANCEL：Esc 触发
const ID_DELETE: i32 = 3;
const ID_EDIT: i32 = 10;

thread_local! {
    static DIALOG: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static FONT: Cell<HFONT> = const { Cell::new(HFONT(std::ptr::null_mut())) };
    static NOTIFY: Cell<(HWND, u32)> = const { Cell::new((HWND(std::ptr::null_mut()), 0)) };
}

pub fn register(instance: HINSTANCE) {
    unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(instance, PCWSTR(1 as *const u16)).unwrap_or_default(), // build.rs 嵌入的图标
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        });
    }
}

/// 供消息循环处理 Tab / 回车 / Esc。
pub fn handles(msg: &MSG) -> bool {
    let d = DIALOG.get();
    !d.is_invalid() && unsafe { IsDialogMessageW(d, msg).as_bool() }
}

/// key 改动后向 `notify` 发送 `message`。
pub fn open(instance: HINSTANCE, notify: HWND, message: u32) -> Result<()> {
    unsafe {
        if !DIALOG.get().is_invalid() {
            let _ = SetForegroundWindow(DIALOG.get());
            return Ok(());
        }
        NOTIFY.set((notify, message));
        let dpi = GetDpiForSystem();
        let px = |v: i32| v * dpi as i32 / 96;
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex = WS_EX_TOPMOST | WS_EX_DLGMODALFRAME;
        let mut r = RECT { left: 0, top: 0, right: px(400), bottom: px(170) };
        AdjustWindowRectExForDpi(&mut r, style, false, ex, dpi)?;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        let hwnd = CreateWindowExW(
            ex,
            CLASS,
            w!("设置 DeepSeek API key"),
            style,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width,
            height,
            None,
            None,
            instance,
            None,
        )?;
        DIALOG.set(hwnd);
        FONT.set(CreateFontW(
            -px(13),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            0,
            w!("Microsoft YaHei UI"),
        ));
        let child = |class: PCWSTR, text: PCWSTR, style: u32, ex, id: i32, (x, y, w, h): (i32, i32, i32, i32)| {
            let c = CreateWindowExW(
                ex,
                class,
                text,
                WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                px(x),
                px(y),
                px(w),
                px(h),
                hwnd,
                HMENU(id as isize as *mut _),
                instance,
                None,
            );
            if let Ok(c) = &c {
                SendMessageW(*c, WM_SETFONT, WPARAM(FONT.get().0 as usize), LPARAM(1));
            }
            c
        };
        let none = WINDOW_EX_STYLE(0);
        let tab = WS_TABSTOP.0;
        child(
            w!("STATIC"),
            w!("key 只保存在本机的 Windows 凭据管理器中，仅用于向 api.deepseek.com 查询余额。"),
            0,
            none,
            0,
            (16, 14, 368, 40),
        )?;
        let edit = child(
            w!("EDIT"),
            w!(""),
            tab | ES_PASSWORD as u32 | ES_AUTOHSCROLL as u32,
            WS_EX_CLIENTEDGE,
            ID_EDIT,
            (16, 62, 368, 28),
        )?;
        let saved = config::saved_key().is_some();
        let cue = if saved { w!("已保存，输入新的 key 可替换") } else { w!("sk-…") };
        SendMessageW(edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
        if saved {
            child(w!("BUTTON"), w!("删除已存的 key"), tab, none, ID_DELETE, (16, 122, 124, 32))?;
        }
        child(w!("BUTTON"), w!("保存"), tab | BS_DEFPUSHBUTTON as u32, none, ID_SAVE, (200, 122, 88, 32))?;
        child(w!("BUTTON"), w!("取消"), tab, none, ID_CANCEL, (296, 122, 88, 32))?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(edit);
        Ok(())
    }
}

unsafe fn changed() {
    let (hwnd, message) = NOTIFY.get();
    let _ = PostMessageW(hwnd, message, WPARAM(0), LPARAM(0));
}

unsafe fn save(hwnd: HWND) {
    let Ok(edit) = GetDlgItem(hwnd, ID_EDIT) else { return };
    let mut buf = [0u16; 600];
    let n = GetWindowTextW(edit, &mut buf) as usize;
    let key = String::from_utf16_lossy(&buf[..n]).trim().to_string();
    buf.fill(0);
    if !config::valid_key(&key) {
        MessageBoxW(hwnd, w!("请输入有效的 API key（不含空格或中文）。"), w!("Quota Bar"), MB_ICONWARNING);
    } else if config::save_key(&key).is_err() {
        MessageBoxW(hwnd, w!("无法写入 Windows 凭据管理器。"), w!("Quota Bar"), MB_ICONERROR);
    } else {
        changed();
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match (wp.0 & 0xFFFF) as i32 {
                ID_SAVE => save(hwnd),
                ID_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                }
                ID_DELETE => {
                    config::delete_key();
                    changed();
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize),
        WM_DESTROY => {
            DIALOG.set(HWND::default());
            let _ = DeleteObject(FONT.replace(HFONT::default()));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
