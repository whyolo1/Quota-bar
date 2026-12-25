//! 三个界面的排版：任务栏条、列表面板、详情面板。长度单位为 DIP。
//! 每个函数在「只量尺寸」和「实际绘制」两种画布上走同一条路径，保证尺寸一致。
use crate::gfx::{rect, rgb, rgba, Canvas, Color, Weight::*};
use crate::model::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

pub struct Theme {
    pub dark: bool,
    bg: Color,
    fg: Color,
    muted: Color,
    line: Color,
    hover: Color,
    track: Color,
    plain: Color,
    danger: Color,
}

impl Theme {
    pub fn new(dark: bool) -> Self {
        if dark {
            Theme {
                dark,
                bg: rgb(0x202020),
                fg: rgb(0xF5F5F5),
                muted: rgba(0xFFFFFF, 0.60),
                line: rgba(0xFFFFFF, 0.10),
                hover: rgba(0xFFFFFF, 0.08),
                track: rgba(0xFFFFFF, 0.14),
                plain: rgba(0xFFFFFF, 0.48),
                danger: rgb(0xFF8A8F),
            }
        } else {
            Theme {
                dark,
                bg: rgb(0xFFFFFF),
                fg: rgb(0x1B1B1B),
                muted: rgba(0x000000, 0.56),
                line: rgba(0x000000, 0.09),
                hover: rgba(0x000000, 0.06),
                track: rgba(0x000000, 0.08),
                plain: rgba(0x000000, 0.30),
                danger: rgb(0xD13438),
            }
        }
    }

    /// 与 orca 相同的阈值：剩余 ≤20% 变黄，≤10% 变红。
    fn health(&self, used: f64, healthy: Color) -> Color {
        if used >= 90.0 {
            rgb(0xF4616B)
        } else if used >= 80.0 {
            rgb(0xDDA520)
        } else {
            healthy
        }
    }
}

const GREEN: Color = rgb(0x5CC09F);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    RefreshAll,
    Refresh(Kind),
    ToggleDisplay,
    Row(Kind),
    SetKey,
    ProxyGuard,
    Autostart,
    Quit,
}

pub type Hits = Vec<(D2D_RECT_F, Action)>;

pub fn hit(hits: &Hits, x: f32, y: f32) -> Option<Action> {
    // 后加入的在上层
    hits.iter()
        .rev()
        .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        .map(|(_, a)| *a)
}

// ---------- 任务栏条 ----------

/// 空间不足时逐级精简：0 全部；1 只留主额度池；2 去掉进度条；3 只留最紧张的一项。
pub const LEVELS: u8 = 4;

fn group_tag(group: &str) -> String {
    match group {
        "" => String::new(),
        "Gemini" => "Gem ".into(),
        "Claude/GPT" => "C/G ".into(),
        other => format!("{} ", other.chars().take(6).collect::<String>()),
    }
}

fn pools(windows: &[Window]) -> Vec<Vec<&Window>> {
    let mut out: Vec<Vec<&Window>> = Vec::new();
    for w in windows {
        match out.iter_mut().find(|p| p[0].group == w.group) {
            Some(p) => p.push(w),
            None => out.push(vec![w]),
        }
    }
    out
}

pub struct StripInput<'a> {
    pub states: &'a [State; 4],
    pub theme: &'a Theme,
    pub show_used: bool,
    pub level: u8,
    pub hover: bool,
    pub height: f32,
}

const STRIP_PAD: f32 = 10.0;

/// 返回总宽度。
pub fn strip(c: &Canvas, input: &StripInput, width: f32) -> f32 {
    let t = input.theme;
    let cy = input.height / 2.0;
    // 近乎透明的底色让整块区域都能接收鼠标。
    c.fill(rect(0.0, 0.0, width, input.height), 0.0, rgba(0, 0.006));
    if input.hover {
        c.fill(rect(0.0, 4.0, width, input.height - 8.0), 5.0, t.hover);
    }
    let mut x = STRIP_PAD;
    for (kind, state) in Kind::ALL.into_iter().zip(input.states) {
        if kind != Kind::ALL[0] {
            x += if input.level >= 2 { 14.0 } else { 18.0 };
        }
        c.icon(kind, x, cy, 16.0, t.fg);
        x += 16.0 + 7.0;
        x += segment(c, input, state, x, cy);
    }
    x + STRIP_PAD
}

fn segment(c: &Canvas, input: &StripInput, state: &State, x0: f32, cy: f32) -> f32 {
    let t = input.theme;
    let stale = state.error.is_some();
    let fade = |mut color: Color| {
        if stale {
            color.a *= 0.5;
        }
        color
    };
    let (top, bottom) = (cy - 8.5, cy + 8.5);
    let Some(snap) = &state.snapshot else {
        let text = if state.blocked {
            "代理未开"
        } else if state.needs_key {
            "未设置 key"
        } else if state.fetching {
            "读取中…"
        } else {
            "不可用"
        };
        return c.text(text, x0, cy, 11.5, Regular, t.muted);
    };
    if let Some(b) = snap.balances.first() {
        let color = if snap.unavailable || b.total <= 0.0 { t.danger } else { t.fg };
        let amount = money(b.total, &b.currency);
        if input.level >= 2 {
            return c.text(&amount, x0, cy, 12.0, Medium, fade(color));
        }
        let a = c.text("余额", x0, top, 11.0, Regular, fade(t.muted));
        let b = c.text(&amount, x0, bottom, 12.0, Medium, fade(color));
        return a.max(b);
    }
    let value_color = |w: &Window| if w.used >= 90.0 { t.danger } else { t.fg };
    if input.level >= 3 {
        let Some(w) = snap.tightest() else { return 0.0 };
        let value = format!("{}%", displayed_percent(w.used, input.show_used));
        return c.text(&value, x0, cy, 12.0, Medium, fade(value_color(w)));
    }
    let mut x = x0;
    let pools = pools(&snap.windows);
    let shown = if input.level == 0 { pools.len() } else { 1 };
    for (i, pool) in pools.iter().take(shown).enumerate() {
        if i > 0 {
            x += 12.0;
        }
        let rows: Vec<(String, &Window)> = pool
            .iter()
            .take(2)
            .map(|w| {
                let tag = if shown > 1 { group_tag(&w.group) } else { String::new() };
                (format!("{tag}{}", w.short_label()), *w)
            })
            .collect();
        let label_w = rows.iter().map(|(l, _)| c.width(l, 11.0, Regular)).fold(0.0, f32::max);
        let value_w = c.width("100%", 11.5, Medium);
        let bar_w = if input.level >= 2 { 0.0 } else { 28.0 + 6.0 };
        for (j, (label, w)) in rows.iter().enumerate() {
            let y = if rows.len() == 1 { cy } else if j == 0 { top } else { bottom };
            let pct = displayed_percent(w.used, input.show_used);
            c.text(label, x, y, 11.0, Regular, fade(t.muted));
            let bx = x + label_w + 6.0;
            if bar_w > 0.0 {
                c.bar(bx, y + 0.5, 28.0, 4.0, pct, t.track, fade(t.health(w.used, t.plain)));
            }
            let right = bx + bar_w + value_w;
            c.text_right(&format!("{pct}%"), right, y, 11.5, Medium, fade(value_color(w)));
        }
        x += label_w + 6.0 + bar_w + value_w;
    }
    x - x0
}

// ---------- 面板 ----------

pub const LIST_W: f32 = 440.0;
pub const DETAIL_W: f32 = 424.0;

pub struct PanelInput<'a> {
    pub states: &'a [State; 4],
    pub theme: &'a Theme,
    pub show_used: bool,
    pub hover: Option<Action>,
    pub selected: Option<Kind>,
    pub proxy_guard: bool,
    pub autostart: bool,
    pub now: i64,
}

fn icon_button(c: &Canvas, p: &PanelInput, hits: &mut Hits, cx: f32, cy: f32, glyph: &str, a: Action) {
    let r = rect(cx - 14.0, cy - 14.0, 28.0, 28.0);
    if p.hover == Some(a) {
        c.fill(r, 6.0, p.theme.hover);
    }
    c.glyph(glyph, cx, cy, 14.0, p.theme.muted);
    hits.push((r, a));
}

/// 「剩余 ⇅」切换按钮，右边缘对齐 `right`。
fn display_toggle(c: &Canvas, p: &PanelInput, hits: &mut Hits, right: f32, cy: f32) {
    let label = if p.show_used { "已用" } else { "剩余" };
    let w = c.width(label, 13.0, Regular) + 34.0;
    let r = rect(right - w, cy - 14.0, w, 28.0);
    if p.hover == Some(Action::ToggleDisplay) {
        c.fill(r, 6.0, p.theme.hover);
    }
    c.text(label, r.left + 8.0, cy, 13.0, Regular, p.theme.muted);
    c.glyph("\u{E8CB}", r.right - 14.0, cy, 12.0, p.theme.muted);
    hits.push((r, Action::ToggleDisplay));
}

/// 列表面板；返回高度。
pub fn list(c: &Canvas, p: &PanelInput, hits: &mut Hits, height: f32) -> f32 {
    let t = p.theme;
    c.fill(rect(0.0, 0.0, LIST_W, height), 0.0, t.bg);
    let w = c.text("使用量", 14.0, 22.0, 15.0, Bold, t.fg);
    c.text("· 所有智能体", 14.0 + w + 6.0, 22.5, 12.0, Regular, t.muted);
    display_toggle(c, p, hits, LIST_W - 44.0, 22.0);
    icon_button(c, p, hits, LIST_W - 26.0, 22.0, "\u{E72C}", Action::RefreshAll);
    c.fill(rect(0.0, 43.0, LIST_W, 1.0), 0.0, t.line);
    let mut y = 44.0;
    for (kind, s) in Kind::ALL.into_iter().zip(p.states) {
        y += list_row(c, p, hits, kind, s, y);
    }
    c.fill(rect(0.0, y, LIST_W, 1.0), 0.0, t.line);
    y += 1.0;
    let check = |on: bool| if on { "\u{E73E}" } else { "" };
    for (label, glyph, action) in [
        ("设置 DeepSeek API key…", "\u{E76C}", Action::SetKey),
        ("代理保护（未走 Mihomo 时暂停查询）", check(p.proxy_guard), Action::ProxyGuard),
        ("开机自动启动", check(p.autostart), Action::Autostart),
        ("退出", "", Action::Quit),
    ] {
        let r = rect(0.0, y, LIST_W, 36.0);
        if p.hover == Some(action) {
            c.fill(r, 0.0, t.hover);
        }
        c.text(label, 14.0, y + 18.0, 13.5, Regular, t.fg);
        if !glyph.is_empty() {
            c.glyph(glyph, LIST_W - 21.0, y + 18.0, 11.0, t.muted);
        }
        hits.push((r, action));
        y += 36.0;
    }
    y
}

fn list_row(c: &Canvas, p: &PanelInput, hits: &mut Hits, kind: Kind, s: &State, y: f32) -> f32 {
    let t = p.theme;
    let pools = s.snapshot.as_ref().map(|s| pools(&s.windows)).unwrap_or_default();
    let h = 36.0 + 20.0 * pools.len().max(1) as f32 + 4.0;
    let r = rect(0.0, y, LIST_W, h);
    if p.selected == Some(kind) || p.hover == Some(Action::Row(kind)) {
        c.fill(r, 0.0, t.hover);
    }
    hits.push((r, Action::Row(kind)));

    let cy = y + 20.0;
    c.stroke(rect(13.5, cy - 11.5, 23.0, 23.0), 11.5, t.line);
    c.icon(kind, 17.5, cy, 15.0, t.fg);
    let mut x = 44.0;
    x += c.text(kind.name(), x, cy, 14.0, Medium, t.fg);
    let plan = s.snapshot.as_ref().and_then(|s| s.plan.as_deref());
    if let Some(plan) = plan {
        x += c.text(&format!(" · {plan}"), x, cy, 14.0, Regular, t.muted);
    }
    let reset = s.snapshot.as_ref().and_then(|s| s.tightest()).and_then(|w| w.resets_at);
    if s.error.is_some() && s.snapshot.is_some() {
        let note = if s.blocked { "代理未开，已暂停" } else { "更新失败，显示旧数据" };
        c.text(note, x + 10.0, cy + 0.5, 12.0, Regular, t.danger);
    } else if let Some(at) = reset {
        c.text(&reset_text(at, p.now), x + 10.0, cy + 0.5, 12.0, Regular, t.muted);
    }
    c.glyph("\u{E76C}", LIST_W - 21.0, y + h / 2.0, 11.0, t.muted);

    let mut ly = y + 45.0;
    let cards = s.snapshot.as_ref().map(|s| s.reset_cards.clone()).unwrap_or_default();
    for (i, pool) in pools.iter().enumerate() {
        let mut x = 44.0;
        for w in pool {
            let group = if w.group.is_empty() { String::new() } else { format!("{} ", w.group) };
            x += c.text(&format!("{group}{}", w.short_label()), x, ly, 12.0, Regular, t.muted) + 7.0;
            let pct = displayed_percent(w.used, p.show_used);
            c.bar(x, ly + 0.5, 28.0, 5.0, pct, t.track, t.health(w.used, t.plain));
            x += 28.0 + 7.0;
            x += c.text(&format!("{pct}%"), x, ly, 12.5, Regular, t.fg) + 14.0;
        }
        if i == 0 && cards.count > 0 {
            x += c.text(&format!("重置卡 ×{}", cards.count), x, ly, 12.0, Medium, t.fg);
            if let Some(at) = cards.expires_at {
                c.text(&format!(" · {}", expiry_text(at, p.now)), x, ly, 12.0, Regular, t.muted);
            }
        }
        ly += 20.0;
    }
    if pools.is_empty() {
        let balances = s.snapshot.as_ref().map(|s| s.balances.as_slice()).unwrap_or_default();
        if balances.is_empty() {
            let text = match &s.error {
                Some(_) if s.blocked => "代理未开，已暂停查询",
                Some(e) => e.as_str(),
                None => "读取中…",
            };
            let short: String = text.chars().take(30).collect();
            c.text(&short, 44.0, ly, 12.0, Regular, t.muted);
        } else {
            let all: Vec<_> = balances.iter().map(|b| money(b.total, &b.currency)).collect();
            let w = c.text("余额", 44.0, ly, 12.0, Regular, t.muted);
            c.text(&all.join(" · "), 44.0 + w + 7.0, ly, 12.5, Medium, t.fg);
        }
    }
    h
}

/// 单个服务的详情面板；返回高度。
pub fn detail(c: &Canvas, p: &PanelInput, hits: &mut Hits, kind: Kind, height: f32) -> f32 {
    let t = p.theme;
    let s = &p.states[kind.index()];
    let right = DETAIL_W - 12.0;
    c.fill(rect(0.0, 0.0, DETAIL_W, height), 0.0, t.bg);
    c.icon(kind, 14.0, 24.0, 16.0, t.fg);
    c.text(kind.name(), 36.0, 24.0, 15.0, Medium, t.fg);
    icon_button(c, p, hits, right - 10.0, 24.0, "\u{E72C}", Action::Refresh(kind));
    let status = if s.fetching {
        "正在刷新…".to_string()
    } else if s.updated_at > 0 {
        ago_text(s.updated_at, p.now)
    } else {
        String::new()
    };
    c.text_right(&status, right - 30.0, 24.0, 12.5, Regular, t.muted);

    let card_top = 44.0;
    let (l, r) = (24.0, DETAIL_W - 24.0);
    let mut y = card_top + 22.0;
    let snap = s.snapshot.as_ref();
    let title = match (kind, snap.and_then(|s| s.plan.as_deref())) {
        (Kind::DeepSeek, _) => "API 余额".to_string(),
        (_, Some(plan)) => format!("{plan} 套餐"),
        _ => "额度".to_string(),
    };
    c.text(&title, l, y, 14.0, Medium, t.fg);
    if snap.is_some_and(|s| !s.windows.is_empty()) {
        display_toggle(c, p, hits, r + 4.0, y);
    }
    y += 20.0;
    if let Some(snap) = snap {
        for w in &snap.windows {
            let pct = displayed_percent(w.used, p.show_used);
            let lw = c.text(&w.long_label(), l, y + 11.0, 13.0, Medium, t.muted);
            if let Some(at) = w.resets_at {
                let text = format!(" · {}", reset_text(at, p.now));
                c.text(&text, l + lw, y + 11.0, 12.5, Regular, t.muted);
            }
            c.text_right(&format!("{pct}%"), r, y + 11.0, 13.0, Medium, t.fg);
            c.bar(l, y + 28.0, r - l, 7.0, pct, t.track, t.health(w.used, GREEN));
            y += 40.0;
        }
        let cards = &snap.reset_cards;
        if cards.count > 0 {
            let lw = c.text("重置卡", l, y + 11.0, 13.0, Medium, t.muted);
            if let Some(at) = cards.expires_at {
                let first = if cards.count > 1 { "最早 " } else { "" };
                let text = format!(" · {first}{}", expiry_text(at, p.now));
                c.text(&text, l + lw, y + 11.0, 12.5, Regular, t.muted);
            }
            c.text_right(&format!("{} 张", cards.count), r, y + 11.0, 13.0, Medium, t.fg);
            y += 26.0;
        }
        for b in &snap.balances {
            c.text(&money(b.total, &b.currency), l, y + 16.0, 24.0, Medium, t.fg);
            let parts = format!(
                "充值 {} · 赠送 {}",
                money(b.topped_up, &b.currency),
                money(b.granted, &b.currency)
            );
            c.text(&parts, l, y + 42.0, 12.5, Regular, t.muted);
            y += 58.0;
        }
        if snap.unavailable {
            y += c.paragraph("余额不足，API 当前不可调用。", l, y, r - l, 12.5, t.danger) + 8.0;
        }
    }
    if let Some(e) = &s.error {
        y += c.paragraph(e, l, y + 2.0, r - l, 12.5, if snap.is_some() { t.danger } else { t.muted }) + 10.0;
        if s.needs_key {
            let label = "设置 API key…";
            let b = rect(l, y, c.width(label, 13.0, Regular) + 24.0, 30.0);
            c.fill(b, 6.0, if p.hover == Some(Action::SetKey) { t.track } else { t.hover });
            c.text(label, l + 12.0, y + 15.0, 13.0, Regular, t.fg);
            hits.push((b, Action::SetKey));
            y += 38.0;
        }
    } else if snap.is_none() {
        c.text("读取中…", l, y + 10.0, 12.5, Regular, t.muted);
        y += 26.0;
    }
    y += 6.0;
    c.stroke(rect(12.5, card_top + 0.5, DETAIL_W - 25.0, y - card_top - 1.0), 9.0, t.line);
    y + 12.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::Gfx;

    fn window(group: &str, minutes: u32, used: f64) -> Window {
        Window { group: group.into(), minutes, used, resets_at: Some(5000) }
    }

    fn states() -> [State; 4] {
        let ok = |windows, balances| State {
            snapshot: Some(Snapshot { windows, balances, ..Default::default() }),
            updated_at: 1,
            ..Default::default()
        };
        let plan = || vec![window("", 300, 20.0), window("", 10080, 10.0)];
        let agy = ["Gemini", "Claude/GPT"].iter().flat_map(|g| [window(g, 300, 0.0), window(g, 10080, 98.0)]);
        let balance = Balance { currency: "CNY".into(), total: 110.0, granted: 10.0, topped_up: 100.0 };
        [ok(plan(), vec![]), ok(plan(), vec![]), ok(agy.collect(), vec![]), ok(vec![], vec![balance])]
    }

    #[test]
    fn strip_levels_shrink() {
        let gfx = Gfx::new().unwrap();
        let (states, theme) = (states(), Theme::new(false));
        let widths: Vec<f32> = (0..LEVELS)
            .map(|level| {
                let input = StripInput { states: &states, theme: &theme, show_used: false, level, hover: false, height: 48.0 };
                strip(&gfx.measuring(), &input, 0.0)
            })
            .collect();
        println!("{widths:?}");
        assert!(widths.windows(2).all(|w| w[1] < w[0] - 20.0), "{widths:?}");
    }

    #[test]
    fn panel_rows_are_clickable() {
        let gfx = Gfx::new().unwrap();
        let (states, theme) = (states(), Theme::new(true));
        let input = PanelInput { states: &states, theme: &theme, show_used: false, hover: None, selected: None, proxy_guard: true, autostart: false, now: 0 };
        let mut hits = Vec::new();
        let h = list(&gfx.measuring(), &input, &mut hits, 0.0);
        assert_eq!(hit(&hits, 100.0, 60.0), Some(Action::Row(Kind::Codex)));
        assert_eq!(hit(&hits, LIST_W - 26.0, 22.0), Some(Action::RefreshAll));
        assert_eq!(hit(&hits, 100.0, h - 5.0), Some(Action::Quit));
        assert_eq!(hit(&hits, 100.0, h + 5.0), None);
        for kind in Kind::ALL {
            assert!(detail(&gfx.measuring(), &input, &mut Vec::new(), kind, 0.0) > 100.0);
        }
    }

    /// 用虚构数据渲染 README 截图的素材，输出到环境变量 QUOTA_BAR_SHOTS 指定的目录：
    /// `cargo test readme_screenshots -- --ignored`
    #[test]
    #[ignore]
    fn readme_screenshots() {
        use crate::gfx::Surface;
        let dir = std::path::PathBuf::from(std::env::var_os("QUOTA_BAR_SHOTS").unwrap());
        let t = now();
        let w = |group: &str, minutes, left: f64, reset_mins: i64| Window {
            group: group.into(),
            minutes,
            used: 100.0 - left,
            resets_at: Some(t + reset_mins * 60),
        };
        let state = |plan: &str, windows, balances| State {
            snapshot: Some(Snapshot {
                plan: (!plan.is_empty()).then(|| plan.into()),
                windows,
                balances,
                ..Default::default()
            }),
            updated_at: t,
            ..Default::default()
        };
        let balance = Balance { currency: "CNY".into(), total: 50.0, granted: 10.0, topped_up: 40.0 };
        let mut states = [
            state("Plus", vec![w("", 300, 80.0, 150), w("", 10080, 60.0, 7200)], vec![]),
            state("Pro", vec![w("", 300, 15.0, 45), w("", 10080, 70.0, 5760)], vec![]),
            state(
                "",
                vec![
                    w("Gemini", 300, 90.0, 200),
                    w("Gemini", 10080, 50.0, 4320),
                    w("Claude/GPT", 300, 100.0, 300),
                    w("Claude/GPT", 10080, 5.0, 1500),
                ],
                vec![],
            ),
            state("", vec![], vec![balance]),
        ];
        states[0].snapshot.as_mut().unwrap().reset_cards =
            ResetCards { count: 2, expires_at: Some(t + 6 * 86400) };
        let (gfx, theme, scale) = (Gfx::new().unwrap(), Theme::new(false), 2.0);
        let save = |name: &str, width: f32, height: f32, draw: &dyn Fn(&Canvas)| {
            let s = Surface::new((width * scale) as i32, (height * scale) as i32).unwrap();
            gfx.paint(&s, scale, draw).unwrap();
            s.save_bmp(&dir.join(name));
        };
        let strip_input =
            StripInput { states: &states, theme: &theme, show_used: false, level: 0, hover: false, height: 48.0 };
        let width = strip(&gfx.measuring(), &strip_input, 0.0).ceil();
        save("strip.bmp", width, 48.0, &|c| {
            c.fill(rect(0.0, 0.0, width, 48.0), 0.0, rgb(0xE6E9F2));
            strip(c, &strip_input, width);
        });
        let input = PanelInput {
            states: &states,
            theme: &theme,
            show_used: false,
            hover: None,
            selected: Some(Kind::Antigravity),
            proxy_guard: true,
            autostart: false,
            now: t,
        };
        let h = list(&gfx.measuring(), &input, &mut Vec::new(), 0.0);
        save("list.bmp", LIST_W, h, &|c| {
            list(c, &input, &mut Vec::new(), h);
        });
        for (name, kind) in [("detail.bmp", Kind::Antigravity), ("detail-codex.bmp", Kind::Codex)] {
            let h = detail(&gfx.measuring(), &input, &mut Vec::new(), kind, 0.0);
            save(name, DETAIL_W, h, &|c| {
                detail(c, &input, &mut Vec::new(), kind, h);
            });
        }
    }
}
