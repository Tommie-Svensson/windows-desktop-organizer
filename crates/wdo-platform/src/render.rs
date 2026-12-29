//! Direct2D drawing into a DirectComposition swap chain bound to one HWND.
//!
//! On Windows 11 24H2+ the desktop host (`Progman`) has `WS_EX_NOREDIRECTIONBITMAP`, so GDI /
//! `UpdateLayeredWindow` content of child windows is not shown; DirectComposition is.

use std::mem::ManuallyDrop;
use std::rc::Rc;

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT,
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice,
    IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows_core::{Interface, w};

/// Straight (non-premultiplied) RGBA colour.
#[derive(Debug, Clone, Copy)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    /// Parse `#RRGGBB` with a separate alpha.
    pub fn from_hex(hex: &str, a: f32) -> Option<Self> {
        let h = hex.trim_start_matches('#');
        if h.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        let c = |s: u32| ((v >> s) & 0xff) as f32 / 255.0;
        Some(Rgba(c(16), c(8), c(0), a))
    }
    fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.0, g: self.1, b: self.2, a: self.3 }
    }
    /// For `Clear` (writes the colour directly into a premultiplied target).
    fn premultiplied(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.0 * self.3, g: self.1 * self.3, b: self.2 * self.3, a: self.3 }
    }
}

const INVISIBLE_GRIP_BG: Rgba = Rgba(1.0, 1.0, 1.0, 0.01);

/// One set of D3D11 / D2D / DirectComposition / DirectWrite objects shared by every panel.
/// (A device per panel costs ~15 MB each.) Single-threaded: create and use on the UI thread.
pub struct GraphicsDevice {
    _d3d: ID3D11Device,
    dxgi: IDXGIDevice,
    factory: IDXGIFactory2,
    d2d: ID2D1Device,
    dcomp: IDCompositionDevice,
    text: IDWriteTextFormat,
    title_fmt: IDWriteTextFormat,
    small: IDWriteTextFormat,
    /// Icon labels: centred, wrapping, ellipsis when it does not fit.
    label: IDWriteTextFormat,
    /// List rows: one line, left / right aligned, ellipsis.
    row: IDWriteTextFormat,
    row_right: IDWriteTextFormat,
    /// For per-note text formats (size chosen by the user).
    dw: IDWriteFactory,
}

impl GraphicsDevice {
    pub fn new() -> crate::Result<Rc<Self>> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.expect("D3D11CreateDevice returned no device");
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let d2f: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&D2D1_FACTORY_OPTIONS::default()))?;
            let d2d = d2f.CreateDevice(&dxgi)?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;

            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fmt = |weight, size: f32| {
                dw.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
            };
            let text = fmt(DWRITE_FONT_WEIGHT_SEMI_BOLD, 15.0)?;
            text.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let title_fmt = fmt(DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0)?;
            title_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            title_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let small = fmt(DWRITE_FONT_WEIGHT_NORMAL, 13.0)?;
            small.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let label = fmt(DWRITE_FONT_WEIGHT_NORMAL, 12.5)?;
            label.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            label.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            label.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            let sign = dw.CreateEllipsisTrimmingSign(&label)?;
            label.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                },
                &sign,
            )?;
            let one_line = |align| -> windows_core::Result<IDWriteTextFormat> {
                let f = fmt(DWRITE_FONT_WEIGHT_NORMAL, 12.5)?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    },
                    &sign,
                )?;
                Ok(f)
            };
            let row = one_line(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let row_right = one_line(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            Ok(Rc::new(Self {
                _d3d: d3d,
                dxgi,
                factory,
                d2d,
                dcomp,
                text,
                title_fmt,
                small,
                label,
                row,
                row_right,
                dw,
            }))
        }
    }

    /// Apply all pending DirectComposition changes (call once after drawing a batch of surfaces).
    pub fn commit(&self) -> crate::Result<()> {
        unsafe { self.dcomp.Commit() }
    }
}

/// A DirectComposition-backed drawing surface for one window.
pub struct CompositionSurface {
    dev: Rc<GraphicsDevice>,
    swap: IDXGISwapChain1,
    dc: ID2D1DeviceContext,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    width: u32,
    height: u32,
}

impl CompositionSurface {
    pub fn new(dev: &Rc<GraphicsDevice>, hwnd: HWND, width: u32, height: u32) -> crate::Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG(0).0 as u32,
                ..Default::default()
            };
            let swap = dev.factory.CreateSwapChainForComposition(&dev.dxgi, &desc, None)?;
            let dc = dev.d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let target = dev.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dev.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            let s = Self { dev: dev.clone(), swap, dc, _target: target, _visual: visual, width, height };
            s.bind_target()?;
            Ok(s)
        }
    }

    fn bind_target(&self) -> crate::Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let bmp = self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.dc.SetTarget(&bmp);
        }
        Ok(())
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Resize the swap chain (the caller redraws afterwards).
    pub fn resize(&mut self, width: u32, height: u32) -> crate::Result<()> {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == (self.width, self.height) {
            return Ok(());
        }
        unsafe {
            self.dc.SetTarget(None);
            self.swap.ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.width = width;
        self.height = height;
        self.bind_target()
    }

    /// Fill the whole surface with one colour (used for invisible hit-test strips).
    pub fn fill(&self, c: Rgba) -> crate::Result<()> {
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&c.premultiplied()));
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    /// Resize grip: transparent square with three diagonal dot rows in the bottom-right corner.
    pub fn draw_grip(&self, c: Rgba) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&INVISIBLE_GRIP_BG.premultiplied()));
            let b = self.dc.CreateSolidColorBrush(&c.d2d(), None)?;
            let s = 2.2f32;
            for (i, j) in [(1, 1), (2, 1), (3, 1), (2, 2), (3, 2), (3, 3)] {
                let cx = w - 4.0 * (4 - i) as f32 + 1.0;
                let cy = h - 4.0 * (j) as f32 + 1.0;
                let r = D2D_RECT_F { left: cx - s / 2.0, top: cy - s / 2.0, right: cx + s / 2.0, bottom: cy + s / 2.0 };
                self.dc.FillRectangle(&r, &b);
            }
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    /// Group body: rounded translucent rectangle, optional small centred text (e.g. portal hint).
    pub fn draw_body(&self, fill: Rgba, radius: f32, text: Option<&str>) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let body = self.dc.CreateSolidColorBrush(&fill.d2d(), None)?;
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 },
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &body);
            let edge = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.22 }, None)?;
            self.dc.DrawRoundedRectangle(&rr, &edge, 1.0, None);
            if let Some(t) = text {
                let white = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.75 }, None)?;
                let wide: Vec<u16> = t.encode_utf16().collect();
                let r = D2D_RECT_F { left: 16.0, top: 40.0, right: w - 16.0, bottom: h - 16.0 };
                self.dc.DrawText(
                    &wide,
                    &self.dev.small,
                    &r,
                    &white,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    /// Group title strip: rounded top, centred title text.
    pub fn draw_title(&self, fill: Rgba, title: &str, radius: f32) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let b = self.dc.CreateSolidColorBrush(&fill.d2d(), None)?;
            // round only the top corners: draw a rounded rect taller than the strip, clipped by the surface
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h + radius },
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &b);
            let white = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.97 }, None)?;
            let wide: Vec<u16> = title.encode_utf16().collect();
            let r = D2D_RECT_F { left: 12.0, top: 0.0, right: w - 12.0, bottom: h };
            self.dc.DrawText(
                &wide,
                &self.dev.title_fmt,
                &r,
                &white,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    /// Draw a group panel: rounded translucent body, optional title strip with text.
    pub fn draw_panel(
        &self,
        fill: Rgba,
        title_bar: Option<(Rgba, f32)>,
        title: &str,
        radius: f32,
    ) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let body = self.dc.CreateSolidColorBrush(&fill.d2d(), None)?;
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 },
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &body);
            let edge = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.18 }, None)?;
            self.dc.DrawRoundedRectangle(&rr, &edge, 1.0, None);
            let mut text_rect = D2D_RECT_F { left: 12.0, top: 0.0, right: w - 12.0, bottom: h.min(32.0) };
            if let Some((bar, bar_h)) = title_bar {
                let b = self.dc.CreateSolidColorBrush(&bar.d2d(), None)?;
                let bar_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: bar_h },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.dc.FillRoundedRectangle(&bar_rect, &b);
                text_rect.bottom = bar_h;
            }
            if !title.is_empty() {
                let white = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.95 }, None)?;
                let wide: Vec<u16> = title.encode_utf16().collect();
                self.dc.DrawText(
                    &wide,
                    &self.dev.text,
                    &text_rect,
                    &white,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    fn note_format(&self, font_px: f32) -> crate::Result<IDWriteTextFormat> {
        unsafe {
            let fmt = self.dev.dw.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_px,
                w!("en-us"),
            )?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            Ok(fmt)
        }
    }

    /// Height of a note's wrapped text at `width` px.
    pub fn measure_note(&self, text: &str, font_px: f32, width: f32) -> crate::Result<f32> {
        if text.trim().is_empty() {
            return Ok(0.0);
        }
        let fmt = self.note_format(font_px)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dev.dw.CreateTextLayout(&wide, &fmt, width.max(1.0), f32::MAX)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok(m.height)
        }
    }

    /// Sticky note: body background and wrapped text below the title strip (or a dim hint when
    /// the note is empty), scrolled up by `scroll` px, text right edge at `text_right`, optional
    /// scrollbar thumb `(top, height, active)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_note(
        &self,
        fill: Rgba,
        radius: f32,
        top: f32,
        text: &str,
        font_px: f32,
        scroll: f32,
        text_right: f32,
        scrollbar: Option<(f32, f32, bool)>,
    ) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            let fmt = self.note_format(font_px)?;
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let body = self.dc.CreateSolidColorBrush(&fill.d2d(), None)?;
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 },
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &body);
            let edge = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.22 }, None)?;
            self.dc.DrawRoundedRectangle(&rr, &edge, 1.0, None);
            let (shown, alpha) = if text.trim().is_empty() { ("Double-click to write…", 0.55) } else { (text, 0.97) };
            let ink = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: alpha }, None)?;
            let shadow =
                self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.45 * alpha }, None)?;
            let wide: Vec<u16> = shown.encode_utf16().collect();
            // Text scrolls inside the body; clip a little below the title strip.
            let clip = D2D_RECT_F { left: 0.0, top: top + 4.0, right: w, bottom: h - 6.0 };
            self.dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            let y0 = top + 10.0 - scroll;
            let r = D2D_RECT_F { left: 14.0, top: y0, right: text_right, bottom: y0 + 1.0e6 };
            let sr = D2D_RECT_F { left: r.left + 1.0, top: r.top + 1.0, right: r.right + 1.0, bottom: r.bottom + 1.0 };
            self.dc.DrawText(&wide, &fmt, &sr, &shadow, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            self.dc.DrawText(&wide, &fmt, &r, &ink, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            self.dc.PopAxisAlignedClip();
            if let Some((t, th, active)) = scrollbar {
                let a = if active { 0.85 } else { 0.5 };
                let b = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a }, None)?;
                let r = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: w - 16.0, top: t, right: w - 10.0, bottom: t + th },
                    radiusX: 3.0,
                    radiusY: 3.0,
                };
                self.dc.FillRoundedRectangle(&r, &b);
            }
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }

    /// Create a GPU bitmap from premultiplied BGRA pixels (usable on every surface of the device).
    pub fn create_bitmap(&self, width: u32, height: u32, bgra: &[u8]) -> crate::Result<ID2D1Bitmap1> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        unsafe {
            self.dc.CreateBitmap(D2D_SIZE_U { width, height }, Some(bgra.as_ptr() as *const _), width * 4, &props)
        }
    }

    /// Folder view: body background plus a grid of icon cells (clipped below the title strip),
    /// an optional centred message and an optional scrollbar thumb `(top, height)`.
    pub fn draw_portal(
        &self,
        fill: Rgba,
        radius: f32,
        top: f32,
        cells: &[PortalCell<'_>],
        message: Option<&str>,
        scrollbar: Option<(f32, f32, bool)>,
    ) -> crate::Result<()> {
        let (w, h) = (self.width as f32, self.height as f32);
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let body = self.dc.CreateSolidColorBrush(&fill.d2d(), None)?;
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 },
                radiusX: radius,
                radiusY: radius,
            };
            self.dc.FillRoundedRectangle(&rr, &body);
            let edge = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.22 }, None)?;
            self.dc.DrawRoundedRectangle(&rr, &edge, 1.0, None);
            self.dc.PushAxisAlignedClip(
                &D2D_RECT_F { left: 1.0, top, right: w - 1.0, bottom: h - 3.0 },
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            let white = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.97 }, None)?;
            let shadow = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.6 }, None)?;
            let hover = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.16 }, None)?;
            let sel = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.55, g: 0.8, b: 1.0, a: 0.35 }, None)?;
            let dim_text = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.7 }, None)?;
            for c in cells {
                let cell = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: c.x + 2.0,
                        top: c.y + 2.0,
                        right: c.x + c.w - 2.0,
                        bottom: c.y + c.h - 2.0,
                    },
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                if c.selected {
                    self.dc.FillRoundedRectangle(&cell, &sel);
                } else if c.hover {
                    self.dc.FillRoundedRectangle(&cell, &hover);
                }
                // List rows: icon at the left, name, details right-aligned. Grid: icon above label.
                let (ix, iy) = if c.list {
                    (c.x + 6.0, c.y + (c.h - c.icon_px) / 2.0)
                } else {
                    (c.x + (c.w - c.icon_px) / 2.0, c.y + 6.0)
                };
                if let Some(bmp) = c.icon {
                    let sz = bmp.GetPixelSize();
                    let scale = (c.icon_px / sz.width.max(1) as f32).min(c.icon_px / sz.height.max(1) as f32);
                    let (bw, bh) = (sz.width as f32 * scale, sz.height as f32 * scale);
                    let dst = D2D_RECT_F {
                        left: ix + (c.icon_px - bw) / 2.0,
                        top: iy + (c.icon_px - bh) / 2.0,
                        right: ix + (c.icon_px + bw) / 2.0,
                        bottom: iy + (c.icon_px + bh) / 2.0,
                    };
                    self.dc.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                }
                let wide: Vec<u16> = c.label.encode_utf16().collect();
                if c.list {
                    let detail_w = if c.detail.is_some() { (c.w * 0.42).min(210.0) } else { 0.0 };
                    let name = D2D_RECT_F {
                        left: ix + c.icon_px + 8.0,
                        top: c.y,
                        right: c.x + c.w - detail_w - 6.0,
                        bottom: c.y + c.h,
                    };
                    self.dc.DrawText(
                        &wide,
                        &self.dev.row,
                        &name,
                        &white,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                    if let Some(d) = c.detail {
                        let dw: Vec<u16> = d.encode_utf16().collect();
                        let dr =
                            D2D_RECT_F { left: name.right + 6.0, top: c.y, right: c.x + c.w - 8.0, bottom: c.y + c.h };
                        self.dc.DrawText(
                            &dw,
                            &self.dev.row_right,
                            &dr,
                            &dim_text,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    continue;
                }
                let ly = iy + c.icon_px + 4.0;
                let lr = D2D_RECT_F {
                    left: c.x + 4.0,
                    top: ly,
                    right: c.x + c.w - 4.0,
                    bottom: (c.y + c.h - 2.0).max(ly + 16.0),
                };
                let sr = D2D_RECT_F {
                    left: lr.left + 1.0,
                    top: lr.top + 1.0,
                    right: lr.right + 1.0,
                    bottom: lr.bottom + 1.0,
                };
                self.dc.DrawText(
                    &wide,
                    &self.dev.label,
                    &sr,
                    &shadow,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                self.dc.DrawText(
                    &wide,
                    &self.dev.label,
                    &lr,
                    &white,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            if let Some(t) = message {
                let dim = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.8 }, None)?;
                let wide: Vec<u16> = t.encode_utf16().collect();
                let r = D2D_RECT_F { left: 16.0, top: top + 16.0, right: w - 16.0, bottom: h - 16.0 };
                self.dc.DrawText(
                    &wide,
                    &self.dev.small,
                    &r,
                    &dim,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.PopAxisAlignedClip();
            if let Some((t, th, active)) = scrollbar {
                // Thumb 6 px wide, 10 px in from the right edge (clear of the resize strip).
                let a = if active { 0.85 } else { 0.5 };
                let b = self.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a }, None)?;
                let r = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: w - 16.0, top: t, right: w - 10.0, bottom: t + th },
                    radiusX: 3.0,
                    radiusY: 3.0,
                };
                self.dc.FillRoundedRectangle(&r, &b);
            }
            self.dc.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
            self.dev.commit()?;
        }
        Ok(())
    }
}

/// One icon cell of a folder view (surface coordinates).
pub struct PortalCell<'a> {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub icon: Option<&'a ID2D1Bitmap1>,
    pub icon_px: f32,
    pub label: &'a str,
    pub hover: bool,
    pub selected: bool,
    /// List layout: one row per item with `detail` (date · size) right-aligned.
    pub list: bool,
    pub detail: Option<&'a str>,
}
