//! Direct2D / DirectWrite 绘制，画进内存位图；任务栏条需要逐像素透明。
use crate::model::Kind;
use windows::core::{w, Result, HSTRING};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub type Color = D2D1_COLOR_F;
pub const fn rgba(hex: u32, a: f32) -> Color {
    Color {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a,
    }
}
pub const fn rgb(hex: u32) -> Color {
    rgba(hex, 1.0)
}

#[derive(Clone, Copy)]
pub enum Weight {
    Regular,
    Medium,
    Bold,
}

const AGY_PIXELS: &[u8; 64 * 64 * 4] = include_bytes!("../assets/antigravity_64_pbgra.bin");
const DEEPSEEK_PIXELS: &[u8; 64 * 64 * 4] = include_bytes!("../assets/deepseek_64_pbgra.bin");

const PIXELS: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

pub struct Gfx {
    dwrite: IDWriteFactory,
    target: ID2D1DCRenderTarget,
    openai: ID2D1PathGeometry,
    claude: ID2D1PathGeometry,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            // 界面很小且极少重绘：软件渲染省显存，也不会遇到设备丢失。
            let target = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: PIXELS,
                ..Default::default()
            })?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let openai =
                svg_path(&d2d, include_str!("../assets/openai.path"), D2D1_FILL_MODE_ALTERNATE)?;
            let claude =
                svg_path(&d2d, include_str!("../assets/claude.path"), D2D1_FILL_MODE_WINDING)?;
            Ok(Gfx { dwrite, target, openai, claude })
        }
    }

    /// 只量尺寸、不绘制的画布。
    pub fn measuring(&self) -> Canvas<'_> {
        Canvas { g: self, draw: false }
    }

    pub fn paint(&self, s: &Surface, scale: f32, f: impl FnOnce(&Canvas)) -> Result<()> {
        unsafe {
            let area = RECT { left: 0, top: 0, right: s.w, bottom: s.h };
            self.target.BindDC(s.dc, &area)?;
            self.target.SetDpi(96.0 * scale, 96.0 * scale);
            self.target.BeginDraw();
            self.target.Clear(Some(&rgba(0, 0.0)));
            f(&Canvas { g: self, draw: true });
            self.target.EndDraw(None, None)
        }
    }
}

/// 32 位预乘 alpha 的内存位图。
pub struct Surface {
    pub dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub w: i32,
    pub h: i32,
}

impl Surface {
    pub fn new(w: i32, h: i32) -> Result<Self> {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap);
            Ok(Surface { dc, bitmap, old, w, h })
        }
    }
}

#[cfg(test)]
impl Surface {
    /// 存成 32 位 BMP，供生成 README 截图。
    pub fn save_bmp(&self, path: &std::path::Path) {
        let size = (self.w * self.h * 4) as usize;
        let mut pixels = vec![0u8; size];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.w,
                biHeight: -self.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let _ = GdiFlush();
            let bits = Some(pixels.as_mut_ptr() as *mut _);
            GetDIBits(self.dc, self.bitmap, 0, self.h as u32, bits, &mut info, DIB_RGB_COLORS);
        }
        let mut out = b"BM".to_vec();
        for v in [54 + size as u32, 0, 54, 40, self.w as u32, (-self.h) as u32] {
            out.extend(v.to_le_bytes());
        }
        out.extend([1, 0, 32, 0]);
        out.extend([0; 24]);
        out.extend(pixels);
        std::fs::write(path, out).unwrap();
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Canvas<'a> {
    g: &'a Gfx,
    draw: bool,
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

const UNBOUNDED: f32 = 10_000.0;

impl Canvas<'_> {
    fn brush(&self, c: Color) -> Option<ID2D1SolidColorBrush> {
        if !self.draw {
            return None;
        }
        unsafe { self.g.target.CreateSolidColorBrush(&c, None).ok() }
    }

    fn layout(
        &self,
        s: &str,
        size: f32,
        weight: Weight,
        max_w: f32,
        icon: bool,
    ) -> Option<(IDWriteTextLayout, DWRITE_TEXT_METRICS)> {
        unsafe {
            let weight = match weight {
                Weight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
                Weight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
                Weight::Bold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            };
            let family = if icon { w!("Segoe Fluent Icons") } else { w!("Segoe UI Variable Text") };
            let format = self
                .g
                .dwrite
                .CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-cn"),
                )
                .ok()?;
            let text = HSTRING::from(s);
            let layout =
                self.g.dwrite.CreateTextLayout(text.as_wide(), &format, max_w, UNBOUNDED).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m).ok()?;
            Some((layout, m))
        }
    }

    fn draw_layout(&self, layout: &IDWriteTextLayout, x: f32, y: f32, c: Color) {
        if let Some(b) = self.brush(c) {
            unsafe {
                let at = D2D_POINT_2F { x, y };
                self.g.target.DrawTextLayout(at, layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
    }

    /// 单行文字，`cy` 为垂直中心；返回宽度。
    pub fn text(&self, s: &str, x: f32, cy: f32, size: f32, weight: Weight, c: Color) -> f32 {
        let Some((l, m)) = self.layout(s, size, weight, UNBOUNDED, false) else { return 0.0 };
        self.draw_layout(&l, x, cy - m.height / 2.0, c);
        m.widthIncludingTrailingWhitespace
    }

    pub fn width(&self, s: &str, size: f32, weight: Weight) -> f32 {
        self.layout(s, size, weight, UNBOUNDED, false)
            .map_or(0.0, |(_, m)| m.widthIncludingTrailingWhitespace)
    }

    pub fn text_right(&self, s: &str, right: f32, cy: f32, size: f32, weight: Weight, c: Color) {
        self.text(s, right - self.width(s, size, weight), cy, size, weight, c);
    }

    /// 自动换行的文字，`y` 为顶部；返回高度。
    pub fn paragraph(&self, s: &str, x: f32, y: f32, max_w: f32, size: f32, c: Color) -> f32 {
        let Some((l, m)) = self.layout(s, size, Weight::Regular, max_w, false) else { return 0.0 };
        self.draw_layout(&l, x, y, c);
        m.height
    }

    /// Segoe Fluent Icons 字形，以 (cx, cy) 为中心。
    pub fn glyph(&self, s: &str, cx: f32, cy: f32, size: f32, c: Color) {
        if let Some((l, m)) = self.layout(s, size, Weight::Regular, UNBOUNDED, true) {
            self.draw_layout(&l, cx - m.width / 2.0, cy - m.height / 2.0, c);
        }
    }

    pub fn fill(&self, r: D2D_RECT_F, radius: f32, c: Color) {
        if let Some(b) = self.brush(c) {
            let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
            unsafe { self.g.target.FillRoundedRectangle(&rr, &b) };
        }
    }

    pub fn stroke(&self, r: D2D_RECT_F, radius: f32, c: Color) {
        if let Some(b) = self.brush(c) {
            let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
            unsafe { self.g.target.DrawRoundedRectangle(&rr, &b, 1.0, None) };
        }
    }

    pub fn bar(&self, x: f32, cy: f32, w: f32, h: f32, percent: u32, track: Color, fill: Color) {
        self.fill(rect(x, cy - h / 2.0, w, h), h / 2.0, track);
        if percent > 0 {
            // 至少画出一个圆点，2% 也看得见。
            let filled = (w * percent.min(100) as f32 / 100.0).max(h);
            self.fill(rect(x, cy - h / 2.0, filled, h), h / 2.0, fill);
        }
    }

    pub fn icon(&self, kind: Kind, x: f32, cy: f32, size: f32, fg: Color) {
        if !self.draw {
            return;
        }
        let y = cy - size / 2.0;
        let t = &self.g.target;
        unsafe {
            match kind {
                Kind::Codex | Kind::Claude => {
                    let (geometry, color) = if kind == Kind::Codex {
                        (&self.g.openai, fg)
                    } else {
                        (&self.g.claude, rgb(0xD97757))
                    };
                    let k = size / 24.0;
                    t.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
                    if let Some(b) = self.brush(color) {
                        t.FillGeometry(geometry, &b, None);
                    }
                    t.SetTransform(&Matrix3x2::identity());
                }
                Kind::Antigravity | Kind::DeepSeek => {
                    let pixels = if kind == Kind::DeepSeek { DEEPSEEK_PIXELS } else { AGY_PIXELS };
                    // 先缩到实际像素再按整像素贴图；直接线性缩小会丢细节、边缘发毛。
                    let (mut dpi, mut dpi_y) = (96.0, 96.0);
                    t.GetDpi(&mut dpi, &mut dpi_y);
                    let k = dpi / 96.0;
                    let n = ((size * k).round() as usize).clamp(1, 64);
                    let small = shrink(pixels, n);
                    let props = D2D1_BITMAP_PROPERTIES { pixelFormat: PIXELS, dpiX: dpi, dpiY: dpi };
                    if let Ok(bmp) = t.CreateBitmap(
                        D2D_SIZE_U { width: n as u32, height: n as u32 },
                        Some(small.as_ptr() as *const _),
                        n as u32 * 4,
                        &props,
                    ) {
                        let snap = |v: f32| (v * k).round() / k;
                        let side = n as f32 / k;
                        t.DrawBitmap(
                            &bmp,
                            Some(&rect(snap(x), snap(y), side, side)),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }
            }
        }
    }
}

/// 面积平均缩小：64×64 → n×n（预乘 alpha，可直接逐通道平均）。
fn shrink(src: &[u8; 64 * 64 * 4], n: usize) -> Vec<u8> {
    let step = 64.0 / n as f32;
    // 目标像素 i 覆盖的源像素及各自的覆盖比例
    let cover = |i: usize| {
        let (from, to) = (i as f32 * step, (i + 1) as f32 * step);
        (from as usize..(to.ceil() as usize).min(64))
            .map(move |s| (s, (to.min(s as f32 + 1.0) - from.max(s as f32)).max(0.0)))
    };
    let mut out = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        for x in 0..n {
            let mut sum = [0f32; 4];
            for (sy, wy) in cover(y) {
                for (sx, wx) in cover(x) {
                    for (c, v) in sum.iter_mut().enumerate() {
                        *v += src[(sy * 64 + sx) * 4 + c] as f32 * wx * wy;
                    }
                }
            }
            out.extend(sum.map(|v| (v / (step * step)).round() as u8));
        }
    }
    out
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

/// SVG path 数据的词法读取：数字可以连写（"0-.19"、"01.476"）。
struct PathReader<'a> {
    d: &'a str,
    i: usize,
}

impl PathReader<'_> {
    fn peek(&mut self) -> Option<u8> {
        let b = self.d.as_bytes();
        while b.get(self.i).is_some_and(|c| c.is_ascii_whitespace() || *c == b',') {
            self.i += 1;
        }
        b.get(self.i).copied()
    }
    fn num(&mut self) -> f32 {
        self.peek();
        let b = self.d.as_bytes();
        let start = self.i;
        if matches!(b.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        let mut dot = false;
        while let Some(c) = b.get(self.i) {
            if !(c.is_ascii_digit() || (*c == b'.' && !dot)) {
                break;
            }
            dot |= *c == b'.';
            self.i += 1;
        }
        self.d[start..self.i].parse().expect("内置图标路径有效")
    }
    fn flag(&mut self) -> bool {
        let c = self.peek();
        self.i += 1;
        c == Some(b'1')
    }
}

/// 图标用到的命令子集：M L H V C S A Z。
unsafe fn svg_path(d2d: &ID2D1Factory, d: &str, mode: D2D1_FILL_MODE) -> Result<ID2D1PathGeometry> {
    let geometry = d2d.CreatePathGeometry()?;
    let sink = geometry.Open()?;
    sink.SetFillMode(mode);
    let mut r = PathReader { d, i: 0 };
    let (mut x, mut y, mut sx, mut sy) = (0f32, 0f32, 0f32, 0f32);
    let mut ctrl: Option<(f32, f32)> = None;
    let mut open = false;
    let mut cmd = b'M';
    while let Some(c) = r.peek() {
        if c.is_ascii_alphabetic() {
            cmd = c;
            r.i += 1;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let op = cmd.to_ascii_uppercase();
        if open && matches!(op, b'M' | b'Z') {
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            open = false;
        }
        if !open && !matches!(op, b'M' | b'Z') {
            sink.BeginFigure(pt(x, y), D2D1_FIGURE_BEGIN_FILLED);
            open = true;
        }
        let mut next_ctrl = None;
        match op {
            b'M' => {
                (x, y) = (ox + r.num(), oy + r.num());
                (sx, sy) = (x, y);
                cmd = if rel { b'l' } else { b'L' }; // 后续坐标对按直线处理
            }
            b'L' => {
                (x, y) = (ox + r.num(), oy + r.num());
                sink.AddLine(pt(x, y));
            }
            b'H' => {
                x = ox + r.num();
                sink.AddLine(pt(x, y));
            }
            b'V' => {
                y = oy + r.num();
                sink.AddLine(pt(x, y));
            }
            b'C' | b'S' => {
                let p1 = if op == b'C' {
                    (ox + r.num(), oy + r.num())
                } else {
                    ctrl.map_or((x, y), |(cx, cy)| (2.0 * x - cx, 2.0 * y - cy))
                };
                let p2 = (ox + r.num(), oy + r.num());
                (x, y) = (ox + r.num(), oy + r.num());
                next_ctrl = Some(p2);
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: pt(p1.0, p1.1),
                    point2: pt(p2.0, p2.1),
                    point3: pt(x, y),
                });
            }
            b'A' => {
                let size = D2D_SIZE_F { width: r.num(), height: r.num() };
                let rotation = r.num();
                let (large, sweep) = (r.flag(), r.flag());
                (x, y) = (ox + r.num(), oy + r.num());
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: pt(x, y),
                    size,
                    rotationAngle: rotation,
                    sweepDirection: if sweep {
                        D2D1_SWEEP_DIRECTION_CLOCKWISE
                    } else {
                        D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                    },
                    arcSize: if large { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                });
            }
            _ => (x, y) = (sx, sy),
        }
        ctrl = next_ctrl;
    }
    if open {
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    }
    sink.Close()?;
    Ok(geometry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_preserves_pixels() {
        assert_eq!(shrink(AGY_PIXELS, 64), AGY_PIXELS);
        for n in [15, 20, 24, 32] {
            let flat = shrink(&[200; 64 * 64 * 4], n);
            assert_eq!(flat.len(), n * n * 4);
            assert!(flat.iter().all(|v| *v == 200));
        }
    }
}
