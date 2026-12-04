//! Screen capture straight from DRM/KMS (root). No portal, no permission
//! dialog: works on the desktop, the lock screen and the login screen.
//! Measured in phase 0, test 4 (1–2 ms per 1080p grab on a linear buffer).

use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use drm::{ClientCapability, Device as _};
use drm::buffer::DrmFourcc;
use drm::control::{Device as ControlDevice, PlaneType, connector, crtc, framebuffer, plane, property};

pub struct Card {
    file: File,
    path: std::path::PathBuf,
    cursor_planes: Vec<CursorPlane>,
    /// Every screen through the graphics card, even buffers the processor could read (tests: `--gpu-copy`).
    force_gpu: bool,
    /// The card's own copy (see `gpu`), made the first time a buffer needs it.
    gpu: std::cell::RefCell<GpuState>,
    /// The kernel's name for the card's driver ("amdgpu", "i915", "qxl"): what a buffer without a modifier is
    /// (see `plain_rows`).
    driver: String,
    /// Tests (`--gpu-check`): every buffer read as a real card's whose layout the kernel does not tell.
    untold: bool,
}

/// Drivers of real cards, which may keep the screen tiled without the kernel saying so. AMD cards before Vega
/// (GCN 1–3, up to the RX 400/500) and the old `radeon` driver have no modifiers at all: their planes list none, the
/// kernel then marks the card `fb_modifiers_not_supported` and GetFB2 gives no modifier, while Mesa keeps a screen
/// in 2D tiles (29/11/2026, from the kernel's source: `amdgpu_dm_plane.c`, `drm_framebuffer.c`). Intel and
/// nouveau give one; they are here should an old kernel not.
const TILING_DRIVERS: [&str; 5] = ["amdgpu", "radeon", "i915", "xe", "nouveau"];

/// Whether a buffer is plain rows of pixels the processor can read as they are. A modifier says it (0 is
/// linear). Without one the layout is the driver's own: plain on virtual cards (qxl, virtio, bochs, vmwgfx,
/// simpledrm…), maybe tiled on a real card, whose driver knows which: read through the card (`gpu`). Cursors are
/// plain rows on every card (the hardware wants them so) and need the processor (their transparency).
fn plain_rows(modifier: Option<u64>, driver: &str, cursor: bool) -> bool {
    match modifier {
        Some(m) => m == 0,
        None => cursor || !TILING_DRIVERS.contains(&driver),
    }
}

enum GpuState {
    Untried,
    Ready(Box<crate::gpu::GpuCopy>),
    Failed(String),
}

/// A cursor plane and the ids of the properties we read from it.
struct CursorPlane {
    handle: plane::Handle,
    crtc_id: property::Handle,
    fb_id: property::Handle,
    crtc_x: property::Handle,
    crtc_y: property::Handle,
    hotspot: Option<(property::Handle, property::Handle)>,
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl drm::Device for Card {}
impl ControlDevice for Card {}

/// The connector a screen shows on, by the kernel's name for it ("HDMI-A-1", "Virtual-2").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub interface: connector::Interface,
    pub id: u32,
}

impl Output {
    pub fn name(&self) -> String {
        format!("{}-{}", self.interface.as_str(), self.id)
    }
}

/// Where a screen sits in the compositor's own coordinates (logical pixels in Mutter's logical layout
/// mode), and its scale: what the absolute pointer is aimed with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
}

impl Default for Stage {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, scale: 1.0 }
    }
}

/// One active output (a monitor).
///
/// `x`, `y`: its place on the remote desktop (physical pixels). `screens()` gives the CRTC's scanout
/// offset, which with one framebuffer per monitor (GNOME/Mutter) is 0, 0 for every monitor: KMS does not
/// know the desktop layout. `layout::place` puts them where the compositor has them (M2, 19/11).
///
/// `width`, `height`: its size as seen (upright); `scan`: its scanout buffer's, which differ when the
/// compositor shows it turned (`transform`, see `turn`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub crtc: crtc::Handle,
    pub output: Option<Output>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scan: (u32, u32),
    pub transform: u32,
    pub stage: Stage,
    pub primary: bool,
}

pub use crate::frame::Frame;

/// The mouse pointer as the display shows it. Compositors put it on its own
/// plane, so it is never in the screen picture (M2, 18/11).
#[derive(Clone)]
pub struct Cursor {
    /// Top-left corner of the cursor buffer, in desktop coordinates.
    pub x: i32,
    pub y: i32,
    /// Where the pointer's tip is inside the buffer, when the driver knows it
    /// (virtual GPUs: qxl, virtio-gpu, vmwgfx). Real GPUs do not carry it.
    pub hotspot: Option<(i32, i32)>,
    pub fb: framebuffer::Handle,
    /// When the picture was copied out of `fb`.
    pub read_at: std::time::Instant,
    /// ARGB8888 (bytes B, G, R, A), premultiplied alpha, top-down.
    pub image: Frame,
}

impl Card {
    pub fn open(path: &Path, force_gpu: bool) -> Result<Self> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        let mut card = Card {
            file: f,
            path: path.to_owned(),
            cursor_planes: Vec::new(),
            force_gpu,
            gpu: std::cell::RefCell::new(GpuState::Untried),
            driver: String::new(),
            untold: false,
        };
        card.driver = card.get_driver().map(|d| d.name().to_string_lossy().into_owned()).unwrap_or_default();
        // The first to open a card while nobody is its master becomes master: started at boot before the
        // login screen, the agent took the card from it and GDM failed ("Session never registered", then
        // "maximum number of display failures reached", 19/11/2026, VM 301). The agent only reads: it lets
        // the master role go at once (an error just means it did not have it).
        let _ = card.release_master_lock();
        // Planes other than the primary one (the cursor) are only listed to
        // clients that ask; virtual GPUs also hide the cursor plane unless the
        // client knows about hotspots. Reading only: we never commit anything.
        let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
        if card.set_client_capability(ClientCapability::Atomic, true).is_ok() {
            let _ = card.set_client_capability(ClientCapability::CursorPlaneHotspot, true);
        }
        card.cursor_planes = card.find_cursor_planes().unwrap_or_else(|e| {
            eprintln!("[capture] no cursor planes: {e:#}");
            Vec::new()
        });
        Ok(card)
    }

    /// Tests (`--gpu-check`): every buffer read as a real card's whose layout the kernel does not tell (AMD
    /// before Vega): through the graphics card, without a modifier.
    pub fn into_untold(mut self) -> Self {
        self.untold = true;
        self
    }

    fn find_cursor_planes(&self) -> Result<Vec<CursorPlane>> {
        let mut out = Vec::new();
        for h in self.plane_handles()? {
            let props = self.get_properties(h)?;
            let mut named = std::collections::HashMap::new();
            let mut is_cursor = false;
            for (&id, &val) in &props {
                let info = self.get_property(id)?;
                let name = info.name().to_string_lossy().into_owned();
                if name == "type" && val == PlaneType::Cursor as u64 {
                    is_cursor = true;
                }
                named.insert(name, id);
            }
            if !is_cursor {
                continue;
            }
            let get = |n: &str| named.get(n).copied();
            let (Some(crtc_id), Some(fb_id), Some(crtc_x), Some(crtc_y)) =
                (get("CRTC_ID"), get("FB_ID"), get("CRTC_X"), get("CRTC_Y"))
            else {
                continue; // no atomic properties: we cannot tell where it is
            };
            let hotspot = get("HOTSPOT_X").zip(get("HOTSPOT_Y"));
            out.push(CursorPlane { handle: h, crtc_id, fb_id, crtc_x, crtc_y, hotspot });
        }
        Ok(out)
    }

    /// The cursor shown on this screen, or None when it is hidden or on another screen.
    /// `previous` is the last cursor read: its picture is reused while the buffer is the
    /// same, for half a second at most (compositors normally put a new picture in a new
    /// buffer, but two quick changes could bring the same buffer back with another picture).
    pub fn cursor(&self, screen: &Screen, previous: Option<&Cursor>) -> Result<Option<Cursor>> {
        for cp in &self.cursor_planes {
            let props = self.get_properties(cp.handle)?;
            let val = |id: property::Handle| props.iter().find(|(h, _)| **h == id).map(|(_, v)| *v);
            if val(cp.crtc_id) != Some(u64::from(u32::from(screen.crtc))) {
                continue;
            }
            let Some(fb) = val(cp.fb_id).and_then(|v| drm::control::from_u32::<framebuffer::Handle>(v as u32)) else {
                return Ok(None); // cursor hidden
            };
            // Signed-range properties come sign-extended in the raw u64.
            let raw_x = val(cp.crtc_x).unwrap_or(0) as i64 as i32;
            let raw_y = val(cp.crtc_y).unwrap_or(0) as i64 as i32;
            let raw_hotspot = cp
                .hotspot
                .and_then(|(hx, hy)| Some((val(hx)? as i64 as i32, val(hy)? as i64 as i32)));
            let (image, read_at) = match previous {
                // (a picture kept from before is already upright)
                Some(p) if p.fb == fb && p.read_at.elapsed() < std::time::Duration::from_millis(500) => (p.image.clone(), p.read_at),
                _ => match self.read_fb(fb, true)? {
                    Some(f) => (crate::turn::upright(&f, screen.transform), std::time::Instant::now()),
                    None => return Ok(None),
                },
            };
            // On a turned screen the plane's place and the tip are the buffer's: turned to the screen as seen.
            let t = screen.transform;
            // `image` is upright already: the sprite as it lies in the buffer has its sides swapped at 90°/270°.
            let raw_sprite = crate::turn::upright_size(t, (image.width, image.height));
            let corners = [(raw_x, raw_y), (raw_x + raw_sprite.0 as i32 - 1, raw_y + raw_sprite.1 as i32 - 1)];
            let seen: Vec<(i32, i32)> = corners.iter().map(|&(cx, cy)| crate::turn::from_scanout(t, screen.scan, cx, cy)).collect();
            let x = seen[0].0.min(seen[1].0) + screen.x;
            let y = seen[0].1.min(seen[1].1) + screen.y;
            // The tip is a point between pixels, not a pixel: turned, it is measured from the sprite's far edge
            // (w − x, not w − 1 − x). Measured 19/11: a pixel's turn put the tip 1 px off at transform 3.
            let hotspot = raw_hotspot.map(|(hx, hy)| {
                crate::turn::from_scanout(t, (raw_sprite.0 + 1, raw_sprite.1 + 1), hx, hy)
            });
            return Ok(Some(Cursor { x, y, hotspot, fb, read_at, image }));
        }
        Ok(None)
    }

    /// Outputs that are lit right now, each with the connector it shows on. Empty when the display
    /// sleeps. Their places are the CRTC offsets until `layout::place` puts them where they belong.
    pub fn screens(&self) -> Result<Vec<Screen>> {
        let res = self.resource_handles().context("DRM resources")?;
        let mut outputs = std::collections::HashMap::new();
        for &c in res.connectors() {
            let Ok(info) = self.get_connector(c, false) else { continue };
            if info.state() != connector::State::Connected {
                continue;
            }
            let crtc = info.current_encoder().and_then(|e| self.get_encoder(e).ok()).and_then(|e| e.crtc());
            if let Some(crtc) = crtc {
                outputs.insert(crtc, Output { interface: info.interface(), id: info.interface_id() });
            }
        }
        let mut out = Vec::new();
        for &h in res.crtcs() {
            let info = self.get_crtc(h)?;
            if let (Some(_fb), Some(mode)) = (info.framebuffer(), info.mode()) {
                let (x, y) = info.position();
                let (w, hgt) = mode.size();
                out.push(Screen {
                    crtc: h,
                    output: outputs.get(&h).copied(),
                    x: x as i32,
                    y: y as i32,
                    width: w.into(),
                    height: hgt.into(),
                    scan: (w.into(), hgt.into()),
                    transform: 0,
                    stage: Stage { x: f64::from(x), y: f64::from(y), scale: 1.0 },
                    primary: false,
                });
            }
        }
        out.sort_by_key(|s| (s.y, s.x));
        Ok(out)
    }

    /// The resolutions the connected outputs offer (width, height), each once.
    pub fn modes(&self) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let Ok(res) = self.resource_handles() else { return out };
        for &c in res.connectors() {
            let Ok(info) = self.get_connector(c, false) else { continue };
            if info.state() != connector::State::Connected {
                continue;
            }
            for m in info.modes() {
                let (w, h) = m.size();
                let size = (u32::from(w), u32::from(h));
                if !out.contains(&size) {
                    out.push(size);
                }
            }
        }
        out
    }

    /// Whether a screen has gone through the graphics card (`gpu`) so far, not the processor.
    pub fn through_card(&self) -> bool {
        matches!(*self.gpu.borrow(), GpuState::Ready(_))
    }

    /// Copy the current scanout buffer of one output.
    pub fn grab(&self, screen: &Screen) -> Result<Option<Frame>> {
        let info = self.get_crtc(screen.crtc)?;
        let Some(fb) = info.framebuffer() else { return Ok(None) };
        self.read_fb(fb, false)
    }

    /// Copy a framebuffer out, 4 bytes a pixel (B G R X/A). A linear XRGB/ARGB 8888 buffer is read by the
    /// processor; anything else (tiled, not mappable, other formats) through the graphics card (`gpu`).
    /// `alpha`: a cursor picture, which needs its transparency: ARGB, by the processor only.
    fn read_fb(&self, fb: framebuffer::Handle, alpha: bool) -> Result<Option<Frame>> {
        let pfb = self.get_planar_framebuffer(fb).context("GetFB2")?;
        let handles = pfb.buffers();
        if handles[0].is_none() {
            bail!("framebuffer has no buffer handle (need root)");
        }
        // Each plane's buffer, exported once (planes may share one).
        let mut exported: Vec<(drm::buffer::Handle, std::os::fd::OwnedFd)> = Vec::new();
        let mut failure = None;
        for h in handles.iter().flatten() {
            if exported.iter().any(|(e, _)| e == h) {
                continue;
            }
            match self.buffer_to_prime_fd(*h, libc_o_rdonly_cloexec()) {
                Ok(fd) => exported.push((*h, fd)),
                Err(e) => {
                    failure = Some(anyhow::Error::new(e).context("export scanout buffer"));
                    break;
                }
            }
        }
        let result = match failure {
            Some(e) => Err(e),
            None => self.read_exported(&pfb, &exported, alpha),
        };
        // The handles GetFB2 gave are ours to close, whatever happened.
        let mut closed = Vec::new();
        for h in handles.iter().flatten() {
            if !closed.contains(h) {
                let _ = self.close_buffer(*h);
                closed.push(*h);
            }
        }
        result
    }

    fn read_exported(&self, pfb: &framebuffer::PlanarInfo, exported: &[(drm::buffer::Handle, std::os::fd::OwnedFd)],
                     alpha: bool) -> Result<Option<Frame>> {
        let (w, h) = pfb.size();
        let format = pfb.pixel_format();
        // DRM_FORMAT_MOD_INVALID is no modifier: the driver's own layout (`plain_rows`).
        let modifier = pfb.modifier().map(u64::from).filter(|m| *m != 0x00ff_ffff_ffff_ffff);
        // Tests (`--gpu-check`): as a real card that does not tell its layout.
        let (modifier, driver) = if self.untold { (None, "amdgpu") } else { (modifier, self.driver.as_str()) };
        let plain = match format {
            DrmFourcc::Argb8888 => true,
            DrmFourcc::Xrgb8888 => !alpha,
            _ => false,
        };
        let mut cpu_failure = None;
        if plain_rows(modifier, driver, alpha) && plain && (alpha || !self.force_gpu) {
            match self.read_rows(pfb, exported) {
                Ok(frame) => return Ok(Some(frame)),
                Err(e) => cpu_failure = Some(e), // NVIDIA's buffers cannot be mapped: through the card
            }
        }
        if alpha {
            let why = cpu_failure.map(|e| format!(": {e}")).unwrap_or_default();
            bail!("cursor buffer the processor cannot read ({format:?}, modifier {modifier:?}{why}): left out");
        }
        let mut gpu = self.gpu.borrow_mut();
        if let GpuState::Untried = *gpu {
            *gpu = match crate::gpu::GpuCopy::new(&self.path) {
                Ok(g) => {
                    eprintln!("[capture] the screen goes through the graphics card ({}): {format:?}, modifier {modifier:?}, \
                               driver {driver}{}",
                              g.renderer, cpu_failure.map(|e| format!(", not mappable ({e})")).unwrap_or_default());
                    GpuState::Ready(Box::new(g))
                }
                Err(e) => {
                    eprintln!("[capture] no copy through the graphics card: {e:#}");
                    GpuState::Failed(format!("{e:#}"))
                }
            };
        }
        let gpu = match &mut *gpu {
            GpuState::Ready(g) => g,
            // A real card that does not tell its layout, and no copy through it here (no EGL: a server with no
            // desktop): read as rows, as before 29/11/2026 (right for a text console's plain buffer).
            GpuState::Failed(_) if modifier.is_none() && plain && !self.untold && !self.force_gpu => {
                return self.read_rows(pfb, exported).map(Some).map_err(|e| {
                    anyhow::Error::new(e).context(format!("{format:?} buffer of {driver} without a modifier"))
                });
            }
            GpuState::Failed(why) => bail!("{format:?} buffer with modifier {modifier:?} and no copy through the graphics card: {why}"),
            GpuState::Untried => unreachable!(),
        };
        let mut planes = Vec::new();
        for (i, h) in pfb.buffers().iter().enumerate() {
            let Some(h) = h else { continue };
            let fd = exported.iter().find(|(e, _)| e == h).map(|(_, fd)| fd).context("plane not exported")?;
            planes.push(crate::gpu::Plane { fd: std::os::fd::AsFd::as_fd(fd), offset: pfb.offsets()[i], pitch: pfb.pitches()[i] });
        }
        let buf = crate::gpu::Buffer { width: w, height: h, fourcc: format as u32, modifier, planes };
        gpu.copy(&buf).map(Some)
    }
}

impl Card {
    /// A buffer of plain rows read by the processor: its dma-buf mapped, or the card's own map of it.
    fn read_rows(&self, pfb: &framebuffer::PlanarInfo, exported: &[(drm::buffer::Handle, std::os::fd::OwnedFd)])
                 -> std::io::Result<Frame> {
        let (w, h) = pfb.size();
        let stride = pfb.pitches()[0] as usize;
        let offset = pfb.offsets()[0] as usize;
        let len = stride * h as usize;
        let file = File::from(exported[0].1.try_clone()?);
        // SAFETY: read-only map of a dma-buf we just exported; we copy it out at once.
        match unsafe { memmap2::MmapOptions::new().len(offset + len).map(&file) } {
            Ok(map) => Ok(Frame { width: w, height: h, stride, data: map[offset..offset + len].to_vec() }),
            // Old kernels' virtual cards cannot map a dma-buf at all (28/11/2026, Debian 12's 6.1 with QXL, the
            // usual SPICE screen of a Proxmox VM: "Function not implemented"), and Mesa has no driver to import
            // it there either: the card's own map of the buffer still reads it. Only then: other cards' buffers
            // that cannot be mapped (NVIDIA's) are tiled, and go through the card.
            Err(e) if e.raw_os_error() == Some(38) => match self.map_by_handle(exported[0].0, offset + len) {
                Ok(map) => Ok(Frame { width: w, height: h, stride, data: map[offset..offset + len].to_vec() }),
                Err(e2) => Err(std::io::Error::other(format!("{e}; the card's own map: {e2}"))),
            },
            Err(e) => Err(e),
        }
    }

    /// A buffer read through the card's own map of it (DRM_IOCTL_MODE_MAP_DUMB on its handle, then the card's file
    /// at the offset it gives): `len` bytes, read-only.
    fn map_by_handle(&self, handle: drm::buffer::Handle, len: usize) -> std::io::Result<memmap2::Mmap> {
        let info = drm_ffi::mode::dumbbuffer::map(self.as_fd(), handle.into(), 0, 0)?;
        // SAFETY: a read-only map of the card's own buffer at the offset it gave; the caller copies it out at once.
        unsafe { memmap2::MmapOptions::new().offset(info.offset).len(len).map(&self.file) }
    }
}

fn libc_o_rdonly_cloexec() -> u32 {
    // O_RDONLY = 0, O_CLOEXEC = 0o2000000 on Linux
    0o2000000
}

/// The card that drives the screens, when `--card` is not given: the first /dev/dri/cardN with a connected
/// output. card0 is not always there (19/11/2026, his desktop: GTX 1660 SUPER as card1 with no screen, the
/// RTX 3060 with all four as card2, no card0 at all). A computer with screens on two cards gets the first;
/// more cards at once is for later.
pub fn find_card() -> std::path::PathBuf {
    let mut cards: Vec<(u32, String)> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let n = name.strip_prefix("card")?.parse().ok()?;
            Some((n, name))
        })
        .collect();
    cards.sort();
    let lit = |card: &str| {
        std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with(&format!("{card}-"))
                && std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected")
        })
    };
    let pick = cards.iter().find(|(_, c)| lit(c)).or(cards.first()).map(|(_, c)| c.as_str()).unwrap_or("card0");
    std::path::PathBuf::from("/dev/dri").join(pick)
}

/// The bounding box of all screens: the remote desktop's size.
pub fn desktop_size(screens: &[Screen]) -> (u32, u32) {
    let w = screens.iter().map(|s| s.x + s.width as i32).max().unwrap_or(0).max(0) as u32;
    let h = screens.iter().map(|s| s.y + s.height as i32).max().unwrap_or(0).max(0) as u32;
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_size_spans_all_screens() {
        let c: crtc::Handle = unsafe { std::mem::transmute(std::num::NonZeroU32::new(1).unwrap()) };
        let a = Screen { crtc: c, output: None, x: 0, y: 0, width: 1920, height: 1080, scan: (1920, 1080),
                         transform: 0, stage: Stage::default(), primary: true };
        let b = Screen { crtc: c, output: None, x: 1920, y: 0, width: 2560, height: 1440, scan: (2560, 1440),
                         transform: 0, stage: Stage::default(), primary: false };
        assert_eq!(desktop_size(&[a, b]), (4480, 1440));
    }

    #[test]
    fn a_real_cards_buffer_without_a_modifier_goes_through_the_card() {
        // AMD before Vega: no modifier, tiles (29/11/2026).
        assert!(!plain_rows(None, "amdgpu", false));
        assert!(!plain_rows(None, "radeon", false));
        assert!(!plain_rows(None, "i915", false));
        // Its cursor is plain rows, read by the processor for its transparency.
        assert!(plain_rows(None, "amdgpu", true));
        // Virtual cards: plain rows, as before (the Debian 12 QXL map, 28/11).
        for virtual_card in ["qxl", "virtio_gpu", "bochs-drm", "vmwgfx", "simpledrm", ""] {
            assert!(plain_rows(None, virtual_card, false), "{virtual_card}");
        }
        // A modifier says it, whatever the driver.
        assert!(plain_rows(Some(0), "amdgpu", false));
        assert!(!plain_rows(Some(0x0100_0000_0000_0001), "i915", false), "X-tiled");
        assert!(!plain_rows(Some(0x0300_0000_0000_0014), "nvidia-drm", false), "NVIDIA block-linear");
    }
}
