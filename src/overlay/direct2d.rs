//! Drawing the overlay with Direct2D, straight onto the swap chain's back
//! buffer after the video has been drawn there.

use super::canvas::{Align, Canvas, Colour, Font};
use super::geometry::Rect;
use anyhow::{Result, anyhow};
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::{HSTRING, Interface, w};

fn d2d(rect: &Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom }
}

fn colour(colour: Colour) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: colour.r, g: colour.g, b: colour.b, a: colour.a }
}

/// The text formats, made for one size of design unit.
struct Formats {
    unit: f32,
    /// In the order of `Font::ALL`.
    formats: Vec<IDWriteTextFormat>,
}

pub struct Direct2d {
    context: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    writer: IDWriteFactory,
    formats: Option<Formats>,
}

impl Direct2d {
    /// # Safety
    /// `back_buffer` must belong to `device` and stay alive as long as this canvas.
    pub unsafe fn new(device: &ID3D11Device, back_buffer: &ID3D11Texture2D) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = factory.CreateDevice(&device.cast::<IDXGIDevice>()?)?;
            let context = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let properties = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let target = context.CreateBitmapFromDxgiSurface(&back_buffer.cast::<IDXGISurface>()?, Some(&properties))?;
            context.SetTarget(&target);
            let writer: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let white = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            let brush = context.CreateSolidColorBrush(&white, None)?;
            Ok(Self { context, brush, writer, formats: None })
        }
    }

    fn format(&self, font: Font, unit: f32) -> Result<IDWriteTextFormat> {
        let style = font.style();
        let family = if style.mono { "Cascadia Mono" } else { "Segoe UI" };
        let weight = if style.bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        let alignment = match style.align {
            Align::Lead => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Centre => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Trail => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        // SAFETY: plain DirectWrite calls with valid arguments.
        unsafe {
            let format = self.writer.CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size * unit,
                w!("en-us"),
            )?;
            format.SetTextAlignment(alignment)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            if !style.wrap {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            Ok(format)
        }
    }

    fn ensure_formats(&mut self, unit: f32) -> Result<()> {
        if self.formats.as_ref().is_some_and(|made| (made.unit - unit).abs() < 0.01) {
            return Ok(());
        }
        let formats = Font::ALL.iter().map(|font| self.format(*font, unit)).collect::<Result<Vec<_>>>()?;
        self.formats = Some(Formats { unit, formats });
        Ok(())
    }
}

impl Canvas for Direct2d {
    fn begin(&mut self, unit: f32, clear: bool) -> Result<()> {
        self.ensure_formats(unit)?;
        // SAFETY: the context and its target are valid for the life of the canvas.
        unsafe {
            self.context.BeginDraw();
            if clear {
                self.context.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
            }
        }
        Ok(())
    }

    fn fill(&mut self, rect: &Rect, radius: f32, fill: Colour) {
        // SAFETY: drawing between `begin` and `end` on a valid context.
        unsafe {
            self.brush.SetColor(&colour(fill));
            if radius <= 0.0 {
                self.context.FillRectangle(&d2d(rect), &self.brush);
            } else {
                let rounded = D2D1_ROUNDED_RECT { rect: d2d(rect), radiusX: radius, radiusY: radius };
                self.context.FillRoundedRectangle(&rounded, &self.brush);
            }
        }
    }

    fn outline(&mut self, rect: &Rect, radius: f32, line: Colour, width: f32) {
        // SAFETY: drawing between `begin` and `end` on a valid context.
        unsafe {
            self.brush.SetColor(&colour(line));
            let rounded = D2D1_ROUNDED_RECT { rect: d2d(rect), radiusX: radius, radiusY: radius };
            self.context.DrawRoundedRectangle(&rounded, &self.brush, width, None);
        }
    }

    fn text(&mut self, text: &str, font: Font, rect: &Rect, ink: Colour) {
        let Some(made) = self.formats.as_ref() else { return };
        let Some(index) = Font::ALL.iter().position(|known| *known == font) else { return };
        // SAFETY: drawing between `begin` and `end` on a valid context.
        unsafe {
            self.brush.SetColor(&colour(ink));
            let wide: Vec<u16> = text.encode_utf16().collect();
            self.context.DrawText(
                &wide,
                &made.formats[index],
                &d2d(rect),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn end(&mut self) -> Result<()> {
        // SAFETY: ends the drawing `begin` started.
        unsafe { self.context.EndDraw(None, None) }.map_err(|e| anyhow!("drawing the overlay failed: {e}"))
    }
}
