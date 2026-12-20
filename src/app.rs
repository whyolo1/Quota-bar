//! 窗口管理：嵌入任务栏的额度条、列表面板、详情面板、右键菜单。
//!
//! 额度条是 Shell_TrayWnd 的分层子窗口，因此会跟随任务栏自动隐藏、全屏让位；
//! 资源管理器重启会连带销毁它，由隐藏的控制窗口负责重建。
use crate::gfx::{Gfx, Surface};
use crate::model::*;
use crate::view::{self, Action, Hits, PanelInput, StripInput, Theme};
use crate::worker::{Workers, WM_APP_DATA};
use crate::{config, guard, keydialog};
use std::cell::{Cell, OnceCell, RefCell};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CONTROLLER_CLASS: PCWSTR = w!("QuotaBarController");
const STRIP_CLASS: PCWSTR = w!("QuotaBarStrip");
const PANEL_CLASS: PCWSTR = w!("QuotaBarPanel");
pub const WM_APP_SHOW: u32 = WM_APP + 2;
const WM_APP_KEY: u32 = WM_APP + 3;
const WM_MOUSELEAVE: u32 = 0x02A3;
const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const EXPLORER: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced");

struct Panel {
    hwnd: HWND,
    surface: RefCell<Option<Surface>>,
    hits: RefCell<Hits>,
    hover: Cell<Option<Action>>,
}

impl Panel {
    fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }
    fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.hover.set(None);
        *self.surface.borrow_mut() = None;
    }
}

/// 决定额度条外观的全部输入；未变化就不重绘。
#[derive(Clone, PartialEq)]
struct StripKey {
    version: u64,
    x: i32,
    w: i32,
    h: i32,
    scale: f32,
    level: u8,
    dark: bool,
    hover: bool,
    show_used: bool,
}

struct App {
    instance: HINSTANCE,
    gfx: Gfx,
    workers: Workers,
    controller: HWND,
    strip: Cell<HWND>,
    strip_key: RefCell<Option<StripKey>>,
    strip_hover: Cell<bool>,
    list: Panel,
    detail: Panel,
    selected: Cell<Option<Kind>>,
    show_used: Cell<bool>,
    closed_at: Cell<Option<Instant>>,
    ticks: Cell<u32>,
    taskbar_created: u32,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

/// App 与界面线程同寿命；窗口初始化期间的早到消息返回 None。
fn app() -> Option<&'static App> {
    // 安全性：OnceCell 一经写入不再移动，且只有界面线程访问，线程结束即进程结束。
    APP.with(|a| a.get().map(|r| unsafe { &*(r as *const App) }))
}

pub fn run() -> Result<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        for (class, proc) in [
            (CONTROLLER_CLASS, controller_proc as unsafe extern "system" fn(_, _, _, _) -> _),
            (STRIP_CLASS, strip_proc),
            (PANEL_CLASS, panel_proc),
        ] {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
        }
        keydialog::register(instance);
        let popup = |class, ex| {
            CreateWindowExW(ex, class, w!("Quota Bar"), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)
        };
        let panel = |ex| -> Result<Panel> {
            let hwnd = popup(PANEL_CLASS, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | ex)?;
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            Ok(Panel { hwnd, surface: None.into(), hits: Vec::new().into(), hover: None.into() })
        };
        let controller = popup(CONTROLLER_CLASS, WS_EX_TOOLWINDOW)?;
        let list = panel(WINDOW_EX_STYLE(0))?;
        let detail = panel(WS_EX_NOACTIVATE)?;
        let state = App {
            instance,
            gfx: Gfx::new()?,
            workers: Workers::start(controller),
            controller,
            strip: Cell::default(),
            strip_key: None.into(),
            strip_hover: false.into(),
            list,
            detail,
            selected: None.into(),
            show_used: config::load_settings().show_used.into(),
            closed_at: None.into(),
            ticks: 0.into(),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        };
        APP.with(|a| {
            let _ = a.set(state);
        });
        if let Some(a) = app() {
            a.update_strip();
        }
        SetTimer(controller, 1, 1000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if !keydialog::handles(&msg) {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

fn system_dark() -> bool {
    config::read_dword(PERSONALIZE, w!("SystemUsesLightTheme")) == Some(0)
}

fn apps_dark() -> bool {
    config::read_dword(PERSONALIZE, w!("AppsUseLightTheme")) == Some(0)
}

struct Slot {
    /// 可用区域，任务栏客户区坐标（像素）。
    left: i32,
    right: i32,
    align_right: bool,
}

/// 任务栏按钮居中时用最左侧的空白；按钮靠左时改放在托盘左边。
unsafe fn find_slot(tray: HWND, scale: f32) -> Slot {
    let px = |v: f32| (v * scale) as i32;
    let bar = window_rect(tray);
    let child = |class| FindWindowExW(tray, None, class, None).ok().map(window_rect);
    let width = bar.right - bar.left;
    if config::read_dword(EXPLORER, w!("TaskbarAl")) == Some(0) {
        let notify = child(w!("TrayNotifyWnd")).map_or(width - px(300.0), |r| r.left - bar.left);
        let tasks = child(w!("ReBarWindow32")).map_or(width / 2, |r| r.right - bar.left);
        return Slot { left: tasks + px(12.0), right: notify - px(8.0), align_right: true };
    }
    // 居中布局下，天气小组件占据最左侧；只有明确关闭（0）时才能贴边。
    let widgets = config::read_dword(EXPLORER, w!("TaskbarDa")) != Some(0);
    let start = child(w!("Start")).map_or(width / 3, |r| r.left - bar.left);
    Slot {
        left: px(if widgets { 170.0 } else { 6.0 }),
        right: start - px(12.0),
        align_right: false,
    }
}

impl App {
    // ---------- 任务栏条 ----------

    fn update_strip(&self) {
        unsafe {
            let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else { return };
            if !IsWindow(self.strip.get()).as_bool() {
                *self.strip_key.borrow_mut() = None;
                let created = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    STRIP_CLASS,
                    w!("Quota Bar"),
                    WS_CHILD | WS_CLIPSIBLINGS,
                    0,
                    0,
                    1,
                    1,
                    tray,
                    None,
                    self.instance,
                    None,
                );
                match created {
                    Ok(hwnd) => self.strip.set(hwnd),
                    Err(_) => return, // 资源管理器正在重启，下一秒再试
                }
            }
            let strip = self.strip.get();
            let scale = GetDpiForWindow(tray) as f32 / 96.0;
            let bar = window_rect(tray);
            let h = bar.bottom - bar.top;
            let slot = find_slot(tray, scale);
            let version = self.workers.shared.version.load(Ordering::Relaxed);
            let states = self.workers.shared.states();
            let theme = Theme::new(system_dark());
            let mut input = StripInput {
                states: &states,
                theme: &theme,
                show_used: self.show_used.get(),
                level: 0,
                hover: self.strip_hover.get(),
                height: h as f32 / scale,
            };
            let fit = (0..view::LEVELS).find_map(|level| {
                input.level = level;
                let w = (view::strip(&self.gfx.measuring(), &input, 0.0) * scale).ceil() as i32;
                (w <= slot.right - slot.left).then_some(w)
            });
            let Some(w) = fit else {
                let _ = ShowWindow(strip, SW_HIDE);
                *self.strip_key.borrow_mut() = None;
                return;
            };
            let key = StripKey {
                version,
                x: if slot.align_right { slot.right - w } else { slot.left },
                w,
                h,
                scale,
                level: input.level,
                dark: theme.dark,
                hover: input.hover,
                show_used: input.show_used,
            };
            if self.strip_key.borrow().as_ref() != Some(&key) {
                let Ok(surface) = Surface::new(w, h) else { return };
                let painted = self.gfx.paint(&surface, scale, |c| {
                    view::strip(c, &input, w as f32 / scale);
                });
                if painted.is_err() {
                    return;
                }
                let _ = SetWindowPos(strip, HWND_TOP, key.x, 0, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    ..Default::default()
                };
                let shown = UpdateLayeredWindow(
                    strip,
                    None,
                    None,
                    Some(&SIZE { cx: w, cy: h }),
                    surface.dc,
                    Some(&POINT::default()),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                *self.strip_key.borrow_mut() = shown.is_ok().then_some(key);
            } else if GetTopWindow(tray).ok() != Some(strip) {
                // 任务栏重排子窗口后把自己放回最上层。
                let _ = SetWindowPos(strip, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    // ---------- 面板 ----------

    /// 重新排版并绘制一个面板；位置由 `place` 根据像素尺寸决定。
    fn render_panel(&self, panel: &Panel, kind: Option<Kind>, place: impl FnOnce(i32, i32, f32) -> (i32, i32)) {
        unsafe {
            let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else { return };
            let scale = GetDpiForWindow(tray) as f32 / 96.0;
            let states = self.workers.shared.states();
            let theme = Theme::new(apps_dark());
            let input = PanelInput {
                states: &states,
                theme: &theme,
                show_used: self.show_used.get(),
                hover: panel.hover.get(),
                selected: self.selected.get().filter(|_| self.detail.visible()),
                proxy_guard: guard::enabled(),
                autostart: config::autostart_enabled(),
                now: now(),
            };
            let draw = |c: &crate::gfx::Canvas, hits: &mut Hits, height: f32| match kind {
                None => view::list(c, &input, hits, height),
                Some(k) => view::detail(c, &input, hits, k, height),
            };
            let width = if kind.is_none() { view::LIST_W } else { view::DETAIL_W };
            let height = draw(&self.gfx.measuring(), &mut Vec::new(), 0.0);
            let (w, h) = ((width * scale).round() as i32, (height * scale).round() as i32);
            let Ok(surface) = Surface::new(w, h) else { return };
            let mut hits = Vec::new();
            let painted = self.gfx.paint(&surface, scale, |c| {
                draw(c, &mut hits, height + 1.0);
            });
            if painted.is_err() {
                return;
            }
            *panel.hits.borrow_mut() = hits;
            *panel.surface.borrow_mut() = Some(surface);
            let dark = BOOL::from(theme.dark);
            let _ = DwmSetWindowAttribute(
                panel.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const _,
                4,
            );
            let (x, y) = place(w, h, scale);
            let r = window_rect(panel.hwnd);
            if (r.left, r.top, r.right - r.left, r.bottom - r.top) != (x, y, w, h) {
                let _ = SetWindowPos(panel.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            }
            let _ = InvalidateRect(panel.hwnd, None, false);
        }
    }

    fn render_list(&self) {
        self.render_panel(&self.list, None, |w, h, scale| unsafe {
            let gap = (8.0 * scale) as i32;
            let tray = FindWindowW(w!("Shell_TrayWnd"), None).map(window_rect).unwrap_or_default();
            let strip = window_rect(self.strip.get());
            // 给右侧的详情面板留位置。
            let both = w + (view::DETAIL_W * scale) as i32 + gap * 2;
            let x = strip.left.min(tray.right - both).max(tray.left + gap);
            (x, tray.top - h - gap)
        });
    }

    fn render_detail(&self) {
        let Some(kind) = self.selected.get() else { return };
        let list = window_rect(self.list.hwnd);
        let row = self.list.hits.borrow().iter().find(|(_, a)| *a == Action::Row(kind)).map(|(r, _)| r.top);
        self.render_panel(&self.detail, Some(kind), |_, h, scale| {
            let y = list.top + (row.unwrap_or(0.0) * scale) as i32;
            (list.right + (4.0 * scale) as i32, y.min(list.bottom - h))
        });
    }

    fn render_visible(&self) {
        if self.list.visible() {
            self.render_list();
            if self.detail.visible() {
                self.render_detail();
            }
        }
    }

    fn show_panel(&self) {
        self.selected.set(None);
        self.workers.refresh_older_than(120);
        self.render_list();
        unsafe {
            let _ = ShowWindow(self.list.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.list.hwnd);
        }
    }

    fn hide_panel(&self) {
        if self.list.visible() {
            self.closed_at.set(Some(Instant::now()));
        }
        self.detail.hide();
        self.list.hide();
        self.selected.set(None);
    }

    fn select(&self, kind: Kind) {
        if self.selected.replace(Some(kind)) != Some(kind) || !self.detail.visible() {
            self.render_detail();
            unsafe {
                let _ = ShowWindow(self.detail.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    fn act(&self, action: Action) {
        match action {
            Action::RefreshAll => Kind::ALL.into_iter().for_each(|k| self.workers.refresh(k)),
            Action::Refresh(k) => self.workers.refresh(k),
            Action::ToggleDisplay => {
                let v = !self.show_used.get();
                self.show_used.set(v);
                self.save_settings();
                self.update_strip();
                self.render_visible();
            }
            Action::Row(k) => self.select(k),
            Action::SetKey => {
                self.hide_panel();
                let _ = keydialog::open(self.instance, self.controller, WM_APP_KEY);
            }
            Action::ProxyGuard => self.toggle_guard(),
            Action::Autostart => {
                config::set_autostart(!config::autostart_enabled());
                self.render_visible();
            }
            Action::Quit => unsafe {
                let _ = DestroyWindow(self.strip.get());
                PostQuitMessage(0);
            },
        }
    }

    fn save_settings(&self) {
        config::save_settings(config::Settings {
            show_used: self.show_used.get(),
            proxy_guard: guard::enabled(),
        });
    }

    fn toggle_guard(&self) {
        if guard::enabled() {
            // 误点一下就可能暴露真实网络，且无法撤回，所以关闭前确认；开启不用。
            self.hide_panel();
            let answer = unsafe {
                MessageBoxW(
                    self.controller,
                    w!("关闭后，即使没有开代理，也会查询 Claude、Codex 和 agy，对方可能看到你的真实网络。\n\n确定关闭代理保护吗？"),
                    w!("Quota Bar"),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST | MB_SETFOREGROUND,
                )
            };
            if answer != IDYES {
                return;
            }
        }
        guard::set_enabled(!guard::enabled());
        self.save_settings();
        // 立即按新设置重新判断。
        Kind::ALL.into_iter().filter(|k| *k != Kind::DeepSeek).for_each(|k| self.workers.refresh(k));
        self.render_visible();
    }

    fn context_menu(&self) {
        self.hide_panel();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let check = |on: bool| MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
            let items = [
                (Action::RefreshAll, w!("立即刷新"), MF_STRING),
                (Action::SetKey, w!("设置 DeepSeek API key…"), MF_STRING),
                (Action::ProxyGuard, w!("代理保护"), check(guard::enabled())),
                (Action::Autostart, w!("开机自动启动"), check(config::autostart_enabled())),
                (Action::Quit, w!("退出"), MF_STRING),
            ];
            for (i, (_, text, flags)) in items.iter().enumerate() {
                let _ = AppendMenuW(menu, *flags, i + 1, *text);
            }
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetForegroundWindow(self.controller);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN;
            let picked = TrackPopupMenu(menu, flags, p.x, p.y, 0, self.controller, None).0;
            let _ = DestroyMenu(menu);
            if let Some((action, ..)) = (picked as usize).checked_sub(1).and_then(|i| items.get(i)) {
                self.act(*action);
            }
        }
    }

    fn tick(&self) {
        self.update_strip();
        let n = self.ticks.get().wrapping_add(1);
        self.ticks.set(n);
        if n % 20 == 0 {
            self.render_visible(); // 倒计时文字
        }
    }
}

unsafe fn track_leave(hwnd: HWND) {
    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    });
}

unsafe extern "system" fn controller_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_TIMER => a.tick(),
        WM_APP_DATA => {
            a.update_strip();
            a.render_visible();
        }
        WM_APP_SHOW => a.show_panel(),
        WM_APP_KEY => a.workers.refresh(Kind::DeepSeek),
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
            a.update_strip();
            a.render_visible();
        }
        _ if msg == a.taskbar_created => a.update_strip(),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn strip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            if !a.strip_hover.replace(true) {
                track_leave(hwnd);
                a.update_strip();
            }
        }
        WM_MOUSELEAVE => {
            a.strip_hover.set(false);
            a.update_strip();
        }
        WM_LBUTTONUP => {
            // 点击额度条时面板会先因失去焦点而关闭，此时不应立刻重新打开。
            let just_closed =
                a.closed_at.take().is_some_and(|t| t.elapsed() < Duration::from_millis(400));
            if a.list.visible() {
                a.hide_panel();
            } else if !just_closed {
                a.show_panel();
            }
        }
        WM_RBUTTONUP => a.context_menu(),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let panel = if hwnd == a.detail.hwnd { &a.detail } else { &a.list };
    let action_at = |lp: LPARAM| {
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let (x, y) = (lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
        view::hit(&panel.hits.borrow(), x / scale, y / scale)
    };
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(s) = panel.surface.borrow().as_ref() {
                let _ = BitBlt(dc, 0, 0, s.w, s.h, s.dc, 0, 0, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
        }
        WM_MOUSEACTIVATE if hwnd == a.detail.hwnd => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let over = action_at(lp);
            if panel.hover.replace(over) != over {
                track_leave(hwnd);
                if let Some(Action::Row(kind)) = over {
                    a.select(kind);
                }
                a.render_visible();
            }
        }
        WM_MOUSELEAVE => {
            if panel.hover.replace(None).is_some() {
                a.render_visible();
            }
        }
        WM_LBUTTONUP => {
            if let Some(action) = action_at(lp) {
                a.act(action);
            }
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => a.hide_panel(),
        WM_ACTIVATE if hwnd == a.list.hwnd && (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => a.hide_panel(),
        WM_CLOSE => a.hide_panel(),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
