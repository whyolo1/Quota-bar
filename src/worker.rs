//! 每家服务一个后台线程，互不拖累；界面线程只读结果，绝不等待网络。
use crate::model::*;
use crate::{guard, providers};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_DATA: u32 = WM_APP + 1;

/// 两次查询的最短间隔（秒），避免连点刷新触发限流。
const MIN_GAP: i64 = 10;

/// 代理未开启时，每隔多久在本机重新检测一次（秒）。
const GUARD_RECHECK: u64 = 10;

pub struct Shared {
    states: Mutex<[State; 4]>,
    pub version: AtomicU64,
    window: AtomicIsize,
}

impl Shared {
    pub fn states(&self) -> [State; 4] {
        self.states.lock().unwrap().clone()
    }
    fn update(&self, kind: Kind, f: impl FnOnce(&mut State)) {
        f(&mut self.states.lock().unwrap()[kind.index()]);
        self.version.fetch_add(1, Ordering::Relaxed);
        let hwnd = HWND(self.window.load(Ordering::Relaxed) as *mut _);
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_DATA, WPARAM(0), LPARAM(0));
        }
    }
}

pub struct Workers {
    pub shared: Arc<Shared>,
    wake: [Sender<()>; 4],
}

impl Workers {
    pub fn start(window: HWND) -> Self {
        let shared = Arc::new(Shared {
            states: Mutex::new(std::array::from_fn(|_| State { fetching: true, ..Default::default() })),
            version: AtomicU64::new(0),
            window: AtomicIsize::new(window.0 as isize),
        });
        let wake = Kind::ALL.map(|kind| {
            let (tx, rx) = channel();
            let shared = shared.clone();
            std::thread::spawn(move || run(kind, &shared, &rx));
            tx
        });
        Workers { shared, wake }
    }

    pub fn refresh(&self, kind: Kind) {
        let _ = self.wake[kind.index()].send(());
    }

    /// 刷新所有早于 `max_age` 秒的数据。
    pub fn refresh_older_than(&self, max_age: i64) {
        let t = now();
        for (kind, s) in Kind::ALL.into_iter().zip(self.shared.states()) {
            if !s.fetching && t - s.updated_at >= max_age {
                self.refresh(kind);
            }
        }
    }
}

fn interval(kind: Kind) -> i64 {
    match kind {
        Kind::Codex => 180,
        Kind::Claude | Kind::Antigravity => 300,
        Kind::DeepSeek => 600,
    }
}

/// 下次自动查询前的等待秒数。
fn next_delay(kind: Kind, failures: u32, next_reset: Option<i64>, t: i64) -> i64 {
    let normal = interval(kind);
    if failures > 0 {
        return (60 << (failures - 1).min(4)).min(normal);
    }
    // 某个窗口即将重置时，重置后马上再查一次。
    match next_reset {
        Some(at) if at > t => (at - t + 5).min(normal),
        _ => normal,
    }
}

fn run(kind: Kind, shared: &Shared, rx: &Receiver<()>) {
    let mut failures = 0u32;
    loop {
        if !guard::allowed(kind) {
            if !shared.states()[kind.index()].blocked {
                shared.update(kind, |s| {
                    s.fetching = false;
                    s.blocked = true;
                    s.error = Some(guard::BLOCKED.into());
                });
            }
            match rx.recv_timeout(Duration::from_secs(GUARD_RECHECK)) {
                Err(RecvTimeoutError::Disconnected) => return,
                _ => continue,
            }
        }
        shared.update(kind, |s| s.fetching = true);
        let result = providers::fetch(kind);
        let t = now();
        let mut hold = None;
        let mut next_reset = None;
        match result {
            Ok(snapshot) => {
                failures = 0;
                next_reset = snapshot.windows.iter().filter_map(|w| w.resets_at).filter(|r| *r > t).min();
                shared.update(kind, |s| {
                    *s = State { snapshot: Some(snapshot), updated_at: t, ..Default::default() }
                });
            }
            Err(f) => {
                failures += 1;
                hold = f.retry_after.map(|s| s as i64);
                shared.update(kind, |s| {
                    s.fetching = false;
                    s.blocked = false;
                    s.error = Some(f.message);
                    s.needs_key = f.needs_key;
                    if f.needs_key {
                        s.snapshot = None; // key 已删除，旧余额不再有意义
                    }
                });
            }
        }
        let delay = hold.unwrap_or_else(|| next_delay(kind, failures, next_reset, t));
        // 被限流时，到点之前手动刷新也不发请求。
        let earliest = t + hold.unwrap_or(MIN_GAP);
        match rx.recv_timeout(Duration::from_secs(delay.max(MIN_GAP) as u64)) {
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) => {
                // 设置新 key 后应立刻查询，不受最短间隔限制。
                let wait = if shared.states()[kind.index()].needs_key { 0 } else { earliest - now() };
                if wait > 0 {
                    shared.update(kind, |s| s.fetching = hold.is_none());
                    std::thread::sleep(Duration::from_secs(wait as u64));
                }
                while rx.try_recv().is_ok() {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays() {
        assert_eq!(next_delay(Kind::Claude, 0, None, 100), 300);
        assert_eq!(next_delay(Kind::Claude, 0, Some(160), 100), 65);
        assert_eq!(next_delay(Kind::Claude, 0, Some(90000), 100), 300);
        assert_eq!(next_delay(Kind::Claude, 1, None, 100), 60);
        assert_eq!(next_delay(Kind::Claude, 99, None, 100), 300);
    }
}
