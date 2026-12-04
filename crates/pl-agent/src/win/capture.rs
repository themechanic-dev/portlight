//! The screens on Windows: DXGI Desktop Duplication, one per screen, on the input desktop (the user's, or
//! the secure one of UAC and the sign-in screen: `follow_input_desktop`). Pictures come as BGRA, the way the
//! encoder takes them.
//!
//! Desktop Duplication sends a picture only when the screen changed. The newest one of each screen is kept,
//! so a new viewer gets every screen at once even when nothing moves.

use anyhow::{Context as _, Result, anyhow};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface as _;

use crate::frame::Frame;
use crate::server::Place;

/// The pointer's picture as RDP takes it: BGRA, straight alpha, rows bottom-up; its hotspot.
#[derive(Clone, PartialEq, Eq)]
pub struct PointerShape {
    pub width: u16,
    pub height: u16,
    pub hot: (u16, u16),
    pub bgra_bottom_up: Vec<u8>,
}

/// A DXGI pointer shape to RDP's 32-bit pointer. Monochrome shapes (AND and XOR masks) and masked colour
/// ones (alpha 0xFF = "invert the screen") have no exact equal: the inverted parts are drawn black with a
/// white edge would be ideal; here they are drawn opaque black, which reads well on light and dark alike.
fn shape_to_rdp(kind: u32, w: u32, h: u32, pitch: u32, hot: (i32, i32), buf: &[u8]) -> Option<PointerShape> {
    const MONOCHROME: u32 = 1;
    const COLOR: u32 = 2;
    const MASKED_COLOR: u32 = 4;
    let (w, pitch) = (w as usize, pitch as usize);
    let rows = if kind == MONOCHROME { h as usize / 2 } else { h as usize };
    if w == 0 || rows == 0 {
        return None;
    }
    let mut px = vec![0u8; w * rows * 4];
    for y in 0..rows {
        for x in 0..w {
            let o = (y * w + x) * 4;
            let pixel: [u8; 4] = match kind {
                MONOCHROME => {
                    let bit = |row: usize| (buf.get(row * pitch + x / 8).copied().unwrap_or(0) >> (7 - x % 8)) & 1;
                    match (bit(y), bit(y + rows)) {
                        (1, 0) => [0, 0, 0, 0],             // transparent
                        (0, 0) => [0, 0, 0, 255],           // black
                        (0, 1) => [255, 255, 255, 255],     // white
                        _ => [0, 0, 0, 255],                // inverted: black
                    }
                }
                COLOR => {
                    let i = y * pitch + x * 4;
                    let b = buf.get(i..i + 4)?;
                    [b[0], b[1], b[2], b[3]]
                }
                MASKED_COLOR => {
                    let i = y * pitch + x * 4;
                    let b = buf.get(i..i + 4)?;
                    if b[3] == 0 {
                        [b[0], b[1], b[2], 255]
                    } else if b[0] == 0 && b[1] == 0 && b[2] == 0 {
                        [0, 0, 0, 0]
                    } else {
                        [0, 0, 0, 255]
                    }
                }
                _ => return None,
            };
            px[o..o + 4].copy_from_slice(&pixel);
        }
    }
    let mut bottom_up = Vec::with_capacity(px.len());
    for y in (0..rows).rev() {
        bottom_up.extend_from_slice(&px[y * w * 4..(y + 1) * w * 4]);
    }
    Some(PointerShape {
        width: w as u16,
        height: rows as u16,
        hot: (hot.0.clamp(0, w as i32 - 1) as u16, hot.1.clamp(0, rows as i32 - 1) as u16),
        bgra_bottom_up: bottom_up,
    })
}

/// The screen at `left, top` as it is now, through GDI: each screen's first picture when the duplication
/// opens. Desktop Duplication's first frame can be black until something on the screen changes (Windows 10
/// 22H2, 28/11/2026: a viewer connecting to a still screen saw black, and the thumbnails were black); its
/// next frames replace this one. BGRA, opaque.
fn gdi_picture(left: i32, top: i32, width: u32, height: u32) -> Option<Frame> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GetDC, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject,
    };
    if width == 0 || height == 0 {
        return None;
    }
    // SAFETY: GDI calls on handles made and freed here; the DIB's memory is read while the bitmap lives.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // rows top-down, as the duplication gives them
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut frame = None;
        if let Ok(bitmap) = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(memory, bitmap.into());
            let copied = BitBlt(memory, 0, 0, width as i32, height as i32, Some(screen), left, top,
                                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0)).is_ok();
            if copied && !bits.is_null() {
                let len = width as usize * height as usize * 4;
                let mut data = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                for px in data.chunks_exact_mut(4) {
                    px[3] = 0xFF; // GDI leaves the fourth byte 0
                }
                frame = Some(Frame { width, height, stride: width as usize * 4, data });
            }
            SelectObject(memory, old);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        frame
    }
}

struct Output {
    name: String,
    /// On the virtual screen (may start left of or above 0).
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    primary: bool,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    latest: Option<Frame>,
}

/// Lost: the desktop switched (UAC, lock, sign-in), the resolution changed, or a full-screen program took the
/// screen: open again.
#[derive(Debug)]
pub struct Lost;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the duplication was lost (desktop switch or mode change)")
    }
}

impl std::error::Error for Lost {}

pub struct Capture {
    outputs: Vec<Output>,
    /// The pointer's newest picture (None: never seen yet), and whether it shows.
    pub pointer: Option<PointerShape>,
    pub pointer_visible: bool,
    /// The virtual screen's top-left corner: the remote desktop starts there (RDP wants it at 0, 0).
    origin: (i32, i32),
}

impl Capture {
    /// Every screen attached to the desktop, on every adapter.
    pub fn open() -> Result<Self> {
        // SAFETY: COM/DXGI calls; every interface is reference-counted by the bindings.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let mut outputs = Vec::new();
            let mut a = 0;
            loop {
                let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(a) {
                    Ok(x) => x,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e).context("EnumAdapters1"),
                };
                a += 1;
                let mut device = None;
                let mut context = None;
                if D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                     None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
                    .is_err()
                {
                    continue;
                }
                let (Some(device), Some(context)) = (device, context) else { continue };
                let mut o = 0;
                loop {
                    let output = match adapter.EnumOutputs(o) {
                        Ok(x) => x,
                        Err(_) => break,
                    };
                    o += 1;
                    let desc = output.GetDesc()?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let output1: IDXGIOutput1 = output.cast()?;
                    let dup = match output1.DuplicateOutput(&device) {
                        Ok(d) => d,
                        Err(e) => {
                            eprintln!("[capture] DuplicateOutput: {e}");
                            continue;
                        }
                    };
                    let r = desc.DesktopCoordinates;
                    let n = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len());
                    let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                    outputs.push(Output {
                        name: String::from_utf16_lossy(&desc.DeviceName[..n]),
                        left: r.left,
                        top: r.top,
                        width,
                        height,
                        primary: r.left == 0 && r.top == 0,
                        device: device.clone(),
                        context: context.clone(),
                        dup,
                        staging: None,
                        latest: gdi_picture(r.left, r.top, width, height),
                    });
                }
            }
            if outputs.is_empty() {
                return Err(anyhow!("no screen to duplicate"));
            }
            outputs.sort_by_key(|o| (o.top, o.left));
            let origin = (outputs.iter().map(|o| o.left).min().unwrap_or(0), outputs.iter().map(|o| o.top).min().unwrap_or(0));
            Ok(Self { outputs, origin, pointer: None, pointer_visible: true })
        }
    }

    /// Where the remote desktop's 0, 0 is on the virtual screen (its leftmost, topmost screen's corner).
    pub fn origin(&self) -> (i32, i32) {
        self.origin
    }

    /// The screens on the remote desktop (moved so that it starts at 0, 0).
    pub fn places(&self) -> Vec<Place> {
        self.outputs
            .iter()
            .map(|o| Place { x: o.left - self.origin.0, y: o.top - self.origin.1, width: o.width, height: o.height, primary: o.primary })
            .collect()
    }

    pub fn describe(&self) -> String {
        let each: Vec<String> =
            self.outputs.iter().map(|o| format!("{} {}x{} at {},{}{}", o.name, o.width, o.height, o.left, o.top,
                                                if o.primary { " primary" } else { "" })).collect();
        each.join("; ")
    }

    /// Screen `index`'s newest picture: `Ok(true)` when it is new since the last call. `Err(Lost)` when the
    /// duplication must be opened again.
    pub fn poll(&mut self, index: usize, wait_ms: u32) -> Result<bool> {
        if index >= self.outputs.len() {
            return Err(anyhow!("no such screen"));
        }
        // SAFETY: COM/D3D11 calls on interfaces we own; the mapped memory is read inside Map/Unmap.
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.outputs[index].dup.AcquireNextFrame(wait_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                // Lost, or no longer valid: a desktop switch (the secure one of Ctrl+Alt+Del gave INVALID_CALL,
                // 19/11/2026), a mode change. Opened again either way.
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == DXGI_ERROR_INVALID_CALL => {
                    return Err(Lost.into());
                }
                Err(e) => return Err(e).context("AcquireNextFrame"),
            }
            // The pointer: whether it shows (on this screen), and its new picture when it changed.
            if info.LastMouseUpdateTime != 0 {
                self.pointer_visible = info.PointerPosition.Visible.as_bool() || self.outputs.len() > 1 && self.pointer_visible;
            }
            if info.PointerShapeBufferSize > 0 {
                let o = &self.outputs[index];
                let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
                let mut needed = 0u32;
                let mut shape = windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                if o.dup.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr().cast(), &mut needed, &mut shape).is_ok() {
                    self.pointer = shape_to_rdp(shape.Type, shape.Width, shape.Height, shape.Pitch, (shape.HotSpot.x, shape.HotSpot.y), &buf);
                }
            }
            let o = &mut self.outputs[index];
            let result = (|| -> Result<bool> {
                // Only the pointer moved, or the first frame of a still screen (black on some, see
                // `gdi_picture`): the picture is the one we have.
                if info.LastPresentTime == 0 && o.latest.is_some() {
                    return Ok(false);
                }
                let texture: ID3D11Texture2D = resource.as_ref().context("no picture")?.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let need_new = match &o.staging {
                    Some(s) => {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        s.GetDesc(&mut d);
                        d.Width != desc.Width || d.Height != desc.Height
                    }
                    None => true,
                };
                if need_new {
                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                        ..desc
                    };
                    let mut staging = None;
                    o.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
                    o.staging = staging;
                }
                let staging = o.staging.as_ref().context("staging texture")?;
                o.context.CopyResource(staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                o.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let (w, h) = (desc.Width as usize, desc.Height as usize);
                let pitch = mapped.RowPitch as usize;
                let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
                let frame = o.latest.get_or_insert_with(|| Frame { width: 0, height: 0, stride: 0, data: Vec::new() });
                frame.width = w as u32;
                frame.height = h as u32;
                frame.stride = w * 4;
                frame.data.clear();
                frame.data.reserve(w * 4 * h);
                for row in 0..h {
                    frame.data.extend_from_slice(&src[row * pitch..row * pitch + w * 4]);
                }
                o.context.Unmap(staging, 0);
                Ok(true)
            })();
            let _ = o.dup.ReleaseFrame();
            result
        }
    }

    /// Screen `index`'s newest picture, if there has been one.
    pub fn latest(&self, index: usize) -> Option<&Frame> {
        self.outputs.get(index)?.latest.as_ref()
    }

    pub fn len(&self) -> usize {
        self.outputs.len()
    }
}
