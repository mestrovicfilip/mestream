//! Takes the picture off the PC's screen without it leaving the graphics
//! card: desktop duplication hands over the screen as a texture, the mouse
//! pointer is drawn in, and the video processor scales it and converts it to
//! the format the encoder reads.

use anyhow::{Context, Result, anyhow};
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, HICON, ICONINFO,
};
use windows::core::Interface;

/// Pictures the encoder may be working on while the next one is prepared.
const POOL: usize = 4;

/// Windows' high-resolution clock, in units of 100 ns.
pub fn clock() -> i64 {
    let mut ticks = 0;
    // SAFETY: writes the counter; cannot fail on supported Windows versions.
    let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
    from_ticks(ticks)
}

fn from_ticks(ticks: i64) -> i64 {
    static FREQUENCY: std::sync::LazyLock<i64> = std::sync::LazyLock::new(|| {
        let mut frequency = 0;
        // SAFETY: as above.
        let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
        frequency.max(1)
    });
    (i128::from(ticks) * 10_000_000 / i128::from(*FREQUENCY)) as i64
}

/// The main screen and the graphics card that draws it.
fn main_screen() -> Result<(IDXGIAdapter1, IDXGIOutput1, RECT)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                let area = output.GetDesc()?.DesktopCoordinates;
                // Windows places the main screen's corner at zero.
                if area.left == 0 && area.top == 0 {
                    return Ok((adapter, output.cast()?, area));
                }
            }
        }
        Err(anyhow!("no screen is connected"))
    }
}

/// Fits the screen into the picture without distorting it.
fn fit(source: (u32, u32), target: (u32, u32)) -> RECT {
    let scale = (f64::from(target.0) / f64::from(source.0)).min(f64::from(target.1) / f64::from(source.1));
    let even = |size: f64, limit: u32| ((size / 2.0).round() as i32 * 2).min(limit as i32);
    let width = even(f64::from(source.0) * scale, target.0);
    let height = even(f64::from(source.1) * scale, target.1);
    let left = (target.0 as i32 - width) / 4 * 2;
    let top = (target.1 as i32 - height) / 4 * 2;
    RECT { left, top, right: left + width, bottom: top + height }
}

/// Everything that depends on the size of the screen.
struct Surfaces {
    size: (u32, u32),
    /// The screen as last seen.
    screen: ID3D11Texture2D,
    /// The same with the mouse pointer drawn in.
    with_pointer: ID3D11Texture2D,
    processor: ID3D11VideoProcessor,
    screen_view: ID3D11VideoProcessorInputView,
    with_pointer_view: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

pub struct Screen {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    output: IDXGIOutput1,
    duplication: IDXGIOutputDuplication,
    surfaces: Option<Surfaces>,
    picture_size: (u32, u32),
    turn: usize,
    pointer_at: Option<(i32, i32)>,
}

impl Screen {
    pub fn open(picture_size: (u32, u32)) -> Result<Self> {
        unsafe {
            let (adapter, output, _) = main_screen()?;
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("could not open the graphics card")?;
            let device = device.ok_or_else(|| anyhow!("no graphics device"))?;
            let context = context.ok_or_else(|| anyhow!("no graphics context"))?;
            // The encoder works on the same device from its own thread.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // A game keeps the graphics card busy: our small jobs go first.
            let dxgi: IDXGIDevice1 = device.cast()?;
            let _ = dxgi.SetGPUThreadPriority(7);
            let _ = dxgi.SetMaximumFrameLatency(1);
            let duplication = output.DuplicateOutput(&device).context("Windows does not let the screen be captured")?;
            Ok(Self {
                video_device: device.cast()?,
                video_context: context.cast()?,
                device,
                context,
                output,
                duplication,
                surfaces: None,
                picture_size,
                turn: 0,
                pointer_at: None,
            })
        }
    }

    /// Waits up to `patience_ms` for the screen to change. Returns when the
    /// new picture appeared on the PC, or `None` if nothing changed.
    pub fn wait_for_change(&mut self, patience_ms: u32) -> Result<Option<i64>> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self.duplication.AcquireNextFrame(patience_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(error) if error.code() == DXGI_ERROR_ACCESS_LOST => {
                    // The resolution changed, a game took over the screen, or
                    // Windows showed its own secure screen.
                    self.duplication = self.output.DuplicateOutput(&self.device).context("the screen is locked")?;
                    return Ok(None);
                }
                Err(error) => return Err(error).context("capturing the screen failed"),
            }
            let copied = resource
                .ok_or_else(|| anyhow!("an empty picture"))
                .and_then(|r| Ok(r.cast::<ID3D11Texture2D>()?))
                .and_then(|picture| self.keep(&picture, &info));
            let _ = self.duplication.ReleaseFrame();
            copied
        }
    }

    unsafe fn keep(&mut self, picture: &ID3D11Texture2D, info: &DXGI_OUTDUPL_FRAME_INFO) -> Result<Option<i64>> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            picture.GetDesc(&mut desc);
            let size = (desc.Width, desc.Height);
            let fresh = self.surfaces.as_ref().is_none_or(|s| s.size != size);
            if fresh {
                self.surfaces = Some(self.create_surfaces(size)?);
            }
            let surfaces = self.surfaces.as_ref().expect("created above");
            let drawn = info.LastPresentTime != 0;
            if drawn || fresh {
                self.context.CopyResource(&surfaces.screen, picture);
            }
            // The pointer moving is only a change if it can be seen.
            let pointer = visible_pointer().map(|(_, x, y)| (x, y));
            let pointer_moved = pointer != self.pointer_at;
            self.pointer_at = pointer;
            Ok(if drawn {
                Some(from_ticks(info.LastPresentTime))
            } else if fresh || pointer_moved {
                Some(clock())
            } else {
                None
            })
        }
    }

    unsafe fn texture(&self, size: (u32, u32), format: DXGI_FORMAT, bind: i32, misc: i32) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc as u32,
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        texture.ok_or_else(|| anyhow!("no texture"))
    }

    unsafe fn create_surfaces(&self, size: (u32, u32)) -> Result<Surfaces> {
        unsafe {
            crate::status!("[screen] {}x{} -> {}x{}", size.0, size.1, self.picture_size.0, self.picture_size.1);
            let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
            let target = D3D11_BIND_RENDER_TARGET.0;
            let screen = self.texture(size, bgra, target, 0)?;
            let with_pointer = self.texture(size, bgra, target, D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0)?;

            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: size.0,
                InputHeight: size.1,
                OutputFrameRate: rate,
                OutputWidth: self.picture_size.0,
                OutputHeight: self.picture_size.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;

            let input_view = |texture: &ID3D11Texture2D| -> Result<ID3D11VideoProcessorInputView> {
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut view = None;
                self.video_device.CreateVideoProcessorInputView(texture, &enumerator, &desc, Some(&mut view))?;
                view.ok_or_else(|| anyhow!("no video input view"))
            };
            let mut outputs = Vec::new();
            for _ in 0..POOL {
                let texture = self.texture(self.picture_size, DXGI_FORMAT_NV12, target, 0)?;
                let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut view = None;
                self.video_device.CreateVideoProcessorOutputView(&texture, &enumerator, &desc, Some(&mut view))?;
                outputs.push((texture, view.ok_or_else(|| anyhow!("no video output view"))?));
            }

            // From full-range RGB to BT.709 with the limited range video uses.
            let from = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let to = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            self.video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &from);
            self.video_context.VideoProcessorSetOutputColorSpace(&processor, &to);
            let whole = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
            let place = fit(size, self.picture_size);
            self.video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole));
            self.video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&place));
            // The driver's own "improvements" cost time and change the picture.
            self.video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            Ok(Surfaces {
                size,
                screen_view: input_view(&screen)?,
                with_pointer_view: input_view(&with_pointer)?,
                screen,
                with_pointer,
                processor,
                outputs,
            })
        }
    }

    /// The screen as last seen, scaled and ready for the encoder. `None`
    /// before the first picture.
    pub fn picture(&mut self) -> Result<Option<ID3D11Texture2D>> {
        let Some(surfaces) = &self.surfaces else { return Ok(None) };
        unsafe {
            let view = match visible_pointer() {
                Some((icon, x, y)) => {
                    self.context.CopyResource(&surfaces.with_pointer, &surfaces.screen);
                    draw_pointer(&surfaces.with_pointer, icon, x, y)?;
                    &surfaces.with_pointer_view
                }
                None => &surfaces.screen_view,
            };
            self.turn = (self.turn + 1) % surfaces.outputs.len();
            let (texture, output_view) = &surfaces.outputs[self.turn];
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(view.clone())),
                ..Default::default()
            };
            let converted = self.video_context.VideoProcessorBlt(
                &surfaces.processor,
                output_view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            converted.context("converting the picture failed")?;
            Ok(Some(texture.clone()))
        }
    }
}

/// The mouse pointer and where it is, unless a game or touch has hidden it.
fn visible_pointer() -> Option<(HICON, i32, i32)> {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is initialised with its size as the call demands.
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    // Touch suppresses the pointer with another flag, so compare exactly.
    (info.flags == CURSOR_SHOWING).then_some((HICON(info.hCursor.0), info.ptScreenPos.x, info.ptScreenPos.y))
}

unsafe fn draw_pointer(texture: &ID3D11Texture2D, icon: HICON, x: i32, y: i32) -> Result<()> {
    unsafe {
        let mut about = ICONINFO::default();
        if GetIconInfo(icon, &mut about).is_err() {
            return Ok(()); // the program that owned it has just gone
        }
        let _ = DeleteObject(about.hbmMask.into());
        let _ = DeleteObject(about.hbmColor.into());
        let surface: IDXGISurface1 = texture.cast()?;
        let canvas = surface.GetDC(false)?;
        let (left, top) = (x - about.xHotspot as i32, y - about.yHotspot as i32);
        let _ = DrawIconEx(canvas, left, top, icon, 0, 0, 0, None, DI_NORMAL);
        surface.ReleaseDC(None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_screen_fills_the_picture_and_others_get_bars() {
        let edges = |r: RECT| (r.left, r.top, r.right, r.bottom);
        assert_eq!(edges(fit((3840, 2160), (1920, 1080))), (0, 0, 1920, 1080));
        assert_eq!(edges(fit((1280, 720), (1920, 1080))), (0, 0, 1920, 1080));
        assert_eq!(edges(fit((1920, 1200), (1920, 1080))), (96, 0, 1824, 1080));
        let ultrawide = fit((3440, 1440), (1920, 1080));
        assert_eq!((ultrawide.left, ultrawide.right), (0, 1920));
        assert!(ultrawide.top > 0 && ultrawide.top % 2 == 0);
    }
}
