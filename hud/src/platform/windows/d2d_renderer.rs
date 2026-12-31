//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/d2d_renderer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Hardware-accelerated Direct3D11 + DXGI Composition SwapChain + DirectComposition + Direct2D + DirectWrite per-pixel-alpha backend implementing `crate::canvas::HudPainter` with automatic GPU device-loss recovery.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::mem::ManuallyDrop, windows::Win32::*, crate::canvas, crate::platform::windows::win32_ffi
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Separate device-independent factories (`DeviceIndependent`) from device-dependent swapchain/D2D targets (`GpuSurface`), recover automatically from `D2DERR_RECREATE_TARGET` / `DXGI_ERROR_DEVICE_REMOVED`, and render strictly on-demand (`0%` idle GPU).
//!    - Never:     Never run a continuous vsync render loop or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `D2DRenderer`, `DeviceIndependent`, `GpuSurface`, and `D2DCanvas` (`HudPainter` implementation).
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND as WinHwnd};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2F, D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteInlineObject, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::core::{Error as WinError, HSTRING, Interface, Result as WinResult};

use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};

use super::win32_ffi::HWND;

const fn rgba_to_d2d(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

const fn to_d2d_rect(rc: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rc.left as f32,
        top: rc.top as f32,
        right: rc.right as f32,
        bottom: rc.bottom as f32,
    }
}

/// Device-independent factories and DirectWrite text formats (survive GPU resets).
struct DeviceIndependent {
    d2d_factory: ID2D1Factory1,
    dwrite_factory: IDWriteFactory,
    fmt_sm: IDWriteTextFormat,
    fmt_bold: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_strike: IDWriteTextFormat,
    ellipsis_sm: IDWriteInlineObject,
    ellipsis_bold: IDWriteInlineObject,
    ellipsis_title: IDWriteInlineObject,
    ellipsis_strike: IDWriteInlineObject,
    round_stroke: ID2D1StrokeStyle,
}

/// Device-dependent GPU surface (rebuilt lazily on `D2DERR_RECREATE_TARGET` / device loss).
struct GpuSurface {
    _d3d_device: ID3D11Device,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    width: u32,
    height: u32,
    dpi: f32,
}

pub struct D2DRenderer {
    hwnd: WinHwnd,
    indep: DeviceIndependent,
    gpu: Option<GpuSurface>,
}

impl D2DRenderer {
    pub fn new(hwnd: HWND) -> WinResult<Self> {
        let indep = create_device_independent()?;
        Ok(Self {
            hwnd: WinHwnd(hwnd),
            indep,
            gpu: None,
        })
    }

    fn ensure_gpu(&mut self, width: u32, height: u32, dpi: f32) -> WinResult<()> {
        let w = width.max(1);
        let h = height.max(1);
        let target_dpi = if dpi.is_finite() && dpi >= 72.0 {
            dpi
        } else {
            96.0
        };
        if let Some(gpu) = self.gpu.as_mut() {
            if gpu.width != w || gpu.height != h || (gpu.dpi - target_dpi).abs() > 0.5 {
                resize_gpu_surface(gpu, w, h, target_dpi)?;
            }
            return Ok(());
        }
        let gpu = create_gpu_surface(&self.indep, self.hwnd, w, h, target_dpi)?;
        self.gpu = Some(gpu);
        Ok(())
    }

    /// Renders one frame into the per-pixel-alpha DirectComposition swapchain.
    /// Automatically recovers once on `D2DERR_RECREATE_TARGET` / `DXGI_ERROR_DEVICE_REMOVED`.
    pub fn render_frame<R, F>(
        &mut self,
        width: u32,
        height: u32,
        dpi: f32,
        draw_fn: F,
    ) -> WinResult<R>
    where
        F: Fn(&dyn HudPainter) -> R,
    {
        for attempt in 0..2 {
            if let Err(err) = self.ensure_gpu(width, height, dpi) {
                self.gpu = None;
                if attempt == 0 && is_device_lost(&err) {
                    continue;
                }
                return Err(err);
            }
            let Some(gpu) = self.gpu.as_mut() else {
                return Err(WinError::from_hresult(D2DERR_RECREATE_TARGET));
            };
            let ctx = &gpu.d2d_ctx;

            // SAFETY: Single-threaded D2D device context bound to a valid DXGI composition backbuffer on the UI thread;
            // `BeginDraw` and `EndDraw` bracket all draw calls before `Present` + `dcomp_device.Commit()`.
            let result = unsafe {
                ctx.BeginDraw();
                ctx.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));

                let canvas = D2DCanvas {
                    ctx,
                    brush: &gpu.brush,
                    indep: &self.indep,
                };
                let ret = draw_fn(&canvas);

                let end_res = ctx.EndDraw(None, None);
                if let Err(err) = end_res {
                    Err(err)
                } else {
                    let pres_hr = gpu.swap_chain.Present(0, DXGI_PRESENT(0));
                    if pres_hr.is_err() {
                        Err(WinError::from_hresult(pres_hr))
                    } else {
                        gpu.dcomp_device.Commit()?;
                        Ok(ret)
                    }
                }
            };

            match result {
                Ok(val) => return Ok(val),
                Err(err) if attempt == 0 && is_device_lost(&err) => {
                    self.gpu = None;
                    continue;
                }
                Err(err) => {
                    if is_device_lost(&err) {
                        self.gpu = None;
                    }
                    return Err(err);
                }
            }
        }
        Err(WinError::from_hresult(D2DERR_RECREATE_TARGET))
    }
}

fn is_device_lost(err: &WinError) -> bool {
    let code = err.code();
    code == D2DERR_RECREATE_TARGET
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
}

fn create_text_format(
    factory: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
) -> WinResult<(IDWriteTextFormat, IDWriteInlineObject)> {
    let family = HSTRING::from("Segoe UI");
    let locale = HSTRING::from("en-us");
    // SAFETY: `factory` is a live COM `IDWriteFactory` and `HSTRING` arguments remain valid for the duration of the call.
    unsafe {
        let fmt = factory.CreateTextFormat(
            &family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            &locale,
        )?;
        let ellipsis = factory.CreateEllipsisTrimmingSign(&fmt)?;
        Ok((fmt, ellipsis))
    }
}

fn create_device_independent() -> WinResult<DeviceIndependent> {
    // SAFETY: Creates single-threaded D2D1 and shared DirectWrite COM factories with standard RAII COM wrappers.
    unsafe {
        let d2d_factory: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

        let (fmt_sm, ellipsis_sm) =
            create_text_format(&dwrite_factory, 12.2, DWRITE_FONT_WEIGHT_NORMAL)?;
        let (fmt_bold, ellipsis_bold) =
            create_text_format(&dwrite_factory, 12.4, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let (fmt_title, ellipsis_title) =
            create_text_format(&dwrite_factory, 14.0, DWRITE_FONT_WEIGHT_BOLD)?;
        let (fmt_strike, ellipsis_strike) =
            create_text_format(&dwrite_factory, 12.2, DWRITE_FONT_WEIGHT_NORMAL)?;

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            ..Default::default()
        };
        let round_stroke = ID2D1Factory::CreateStrokeStyle(&d2d_factory, &stroke_props, None)?;

        Ok(DeviceIndependent {
            d2d_factory,
            dwrite_factory,
            fmt_sm,
            fmt_bold,
            fmt_title,
            fmt_strike,
            ellipsis_sm,
            ellipsis_bold,
            ellipsis_title,
            ellipsis_strike,
            round_stroke,
        })
    }
}

fn create_d3d11_device() -> WinResult<ID3D11Device> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let mut device: Option<ID3D11Device> = None;
    // SAFETY: `D3D11CreateDevice` initializes `device` via a valid out-pointer using default hardware adapter, falling back to WARP software rasterizer if hardware D3D11 is unavailable.
    let hw_res = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    };
    if hw_res.is_ok()
        && let Some(dev) = device
    {
        return Ok(dev);
    }
    let mut warp_dev: Option<ID3D11Device> = None;
    // SAFETY: Fallback WARP software D3D11 device creation with identical BGRA support flags.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut warp_dev),
            None,
            None,
        )?;
    }
    warp_dev.ok_or_else(|| WinError::from_hresult(D2DERR_RECREATE_TARGET))
}

fn bind_backbuffer(
    d2d_ctx: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
    dpi: f32,
) -> WinResult<ID2D1Bitmap1> {
    // SAFETY: Queries buffer 0 of the composition swapchain and binds it as the premultiplied BGRA8 target bitmap of `d2d_ctx`.
    unsafe {
        let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: ManuallyDrop::new(None),
        };
        let bmp = d2d_ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
        d2d_ctx.SetTarget(&bmp);
        d2d_ctx.SetDpi(dpi, dpi);
        Ok(bmp)
    }
}

fn create_gpu_surface(
    indep: &DeviceIndependent,
    hwnd: WinHwnd,
    width: u32,
    height: u32,
    dpi: f32,
) -> WinResult<GpuSurface> {
    // SAFETY: Initializes D3D11 -> DXGI -> D2D1 -> DirectComposition visual tree bound to `hwnd` (`WS_EX_NOREDIRECTIONBITMAP`); all COM objects are owned by `GpuSurface` and released via RAII `Drop`.
    unsafe {
        let d3d_device = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let d2d_device = indep.d2d_factory.CreateDevice(&dxgi_device)?;
        let d2d_ctx = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        d2d_ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let adapter = dxgi_device.GetAdapter()?;
        let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain = dxgi_factory.CreateSwapChainForComposition(&d3d_device, &desc, None)?;
        let target_bitmap = bind_backbuffer(&d2d_ctx, &swap_chain, dpi)?;

        let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
        let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
        let dcomp_visual = dcomp_device.CreateVisual()?;
        dcomp_visual.SetContent(&swap_chain)?;
        dcomp_target.SetRoot(&dcomp_visual)?;
        dcomp_device.Commit()?;

        let rt: ID2D1RenderTarget = d2d_ctx.cast()?;
        let brush = rt.CreateSolidColorBrush(
            &D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            None,
        )?;

        Ok(GpuSurface {
            _d3d_device: d3d_device,
            _d2d_device: d2d_device,
            d2d_ctx,
            swap_chain,
            dcomp_device,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            target_bitmap: Some(target_bitmap),
            brush,
            width,
            height,
            dpi,
        })
    }
}

fn resize_gpu_surface(gpu: &mut GpuSurface, width: u32, height: u32, dpi: f32) -> WinResult<()> {
    // SAFETY: Detaches `target_bitmap` before `IDXGISwapChain1::ResizeBuffers` so zero outstanding backbuffer references remain, then rebinds buffer 0.
    unsafe {
        gpu.d2d_ctx.SetTarget(None);
        gpu.target_bitmap = None;
        gpu.swap_chain.ResizeBuffers(
            2,
            width,
            height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_SWAP_CHAIN_FLAG(0),
        )?;
        let bmp = bind_backbuffer(&gpu.d2d_ctx, &gpu.swap_chain, dpi)?;
        gpu.target_bitmap = Some(bmp);
        gpu.width = width;
        gpu.height = height;
        gpu.dpi = dpi;
        Ok(())
    }
}

struct D2DCanvas<'a> {
    ctx: &'a ID2D1DeviceContext,
    brush: &'a ID2D1SolidColorBrush,
    indep: &'a DeviceIndependent,
}

impl D2DCanvas<'_> {
    fn set_color(&self, color: Rgba) {
        // SAFETY: `self.brush` is a live solid-color brush owned by the active `GpuSurface` on the UI thread.
        unsafe {
            self.brush.SetColor(&rgba_to_d2d(color));
        }
    }
}

impl HudPainter for D2DCanvas<'_> {
    fn fill_rect(&self, rc: Rect, color: Rgba) {
        self.set_color(color);
        // SAFETY: Called strictly inside `D2DRenderer::render_frame` between `BeginDraw` and `EndDraw`.
        unsafe {
            self.ctx.FillRectangle(&to_d2d_rect(rc), self.brush);
        }
    }

    fn fill_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba) {
        self.set_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: to_d2d_rect(rc),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: Valid `D2D1_ROUNDED_RECT` and brush inside active `BeginDraw`/`EndDraw` scope.
        unsafe {
            self.ctx.FillRoundedRectangle(&rr, self.brush);
        }
    }

    fn stroke_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba, stroke_w: f32) {
        self.set_color(color);
        let inset = stroke_w * 0.5;
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rc.left as f32 + inset,
                top: rc.top as f32 + inset,
                right: rc.right as f32 - inset,
                bottom: rc.bottom as f32 - inset,
            },
            radiusX: (radius - inset).max(0.0),
            radiusY: (radius - inset).max(0.0),
        };
        // SAFETY: Valid `D2D1_ROUNDED_RECT` and brush inside active `BeginDraw`/`EndDraw` scope.
        unsafe {
            self.ctx
                .DrawRoundedRectangle(&rr, self.brush, stroke_w, None);
        }
    }

    fn fill_ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, color: Rgba) {
        self.set_color(color);
        // SAFETY: Valid `D2D1_ELLIPSE` and brush inside active `BeginDraw`/`EndDraw` scope.
        unsafe {
            self.ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: rx,
                    radiusY: ry,
                },
                self.brush,
            );
        }
    }

    fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgba, width: f32) {
        self.set_color(color);
        // SAFETY: Valid endpoints, round stroke style, and brush inside active `BeginDraw`/`EndDraw` scope.
        unsafe {
            self.ctx.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                self.brush,
                width,
                Some(&self.indep.round_stroke),
            );
        }
    }

    fn draw_text(
        &self,
        rc: Rect,
        text: &str,
        style: TextStyle,
        color: Rgba,
        align: TextAlign,
        valign: TextVAlign,
        wrap: bool,
        ellipsis: bool,
    ) {
        if text.is_empty() {
            return;
        }
        let w = (rc.right - rc.left).max(1) as f32;
        let h = (rc.bottom - rc.top).max(1) as f32;

        let (fmt, ell_obj) = match style {
            TextStyle::Small => (&self.indep.fmt_sm, &self.indep.ellipsis_sm),
            TextStyle::Bold => (&self.indep.fmt_bold, &self.indep.ellipsis_bold),
            TextStyle::Title => (&self.indep.fmt_title, &self.indep.ellipsis_title),
            TextStyle::Strike => (&self.indep.fmt_strike, &self.indep.ellipsis_strike),
        };

        let utf16: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `utf16` slice lives across `CreateTextLayout`, and `layout` COM object is drawn immediately inside `BeginDraw`/`EndDraw` before dropping.
        unsafe {
            let Ok(layout) = self
                .indep
                .dwrite_factory
                .CreateTextLayout(&utf16, fmt, w, h)
            else {
                return;
            };
            let _ = layout.SetTextAlignment(match align {
                TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = layout.SetParagraphAlignment(match valign {
                TextVAlign::Top => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                TextVAlign::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            });
            let _ = layout.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            if ellipsis {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trim, ell_obj);
            }
            if style == TextStyle::Strike {
                let _ = layout.SetStrikethrough(
                    true,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: utf16.len() as u32,
                    },
                );
            }

            self.set_color(color);
            self.ctx.DrawTextLayout(
                D2D_POINT_2F {
                    x: (rc.left as f32).round(),
                    y: (rc.top as f32).round(),
                },
                &layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }
}
