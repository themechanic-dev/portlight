//! The screen's picture through the graphics card (M2, 19/11/2026), for scanout buffers the processor cannot
//! read as they are: real cards keep the screen tiled (Intel, AMD: a modifier other than linear, or none at all
//! on AMD before Vega, where the driver itself knows the tiles), and NVIDIA's buffers cannot be mapped at all. The buffer is handed to the card itself (EGL, dma-buf import with its
//! modifier), drawn into a plain picture by a small shader and read back, 4 bytes a pixel, B G R X.
//!
//! The EGL device is the one that drives the card (EGL_EXT_device_drm); without one, Mesa's surfaceless
//! platform (its own choice of device, the processor's llvmpipe in a VM). Measured 19/11 on VM 301: llvmpipe's
//! surfaceless platform imports dma-bufs with modifiers (EGL_EXT_image_dma_buf_import_modifiers) and samples them
//! as external images (GL_OES_EGL_image_external_essl3). libEGL is loaded only when needed: the agent starts on
//! machines without it.

use std::ffi::{CStr, c_char, c_void};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use glow::HasContext as _;
use khronos_egl as egl;

use crate::capture::Frame;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

// EGL_EXT_image_dma_buf_import(_modifiers), EGL_EXT_platform_device, EGL_EXT_device_drm, EGL_MESA_platform_surfaceless
const LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;
const LINUX_DRM_FOURCC_EXT: egl::Attrib = 0x3271;
const PLANE_FD: [egl::Attrib; 4] = [0x3272, 0x3275, 0x3278, 0x3440];
const PLANE_OFFSET: [egl::Attrib; 4] = [0x3273, 0x3276, 0x3279, 0x3441];
const PLANE_PITCH: [egl::Attrib; 4] = [0x3274, 0x3277, 0x327A, 0x3442];
const PLANE_MODIFIER_LO: [egl::Attrib; 4] = [0x3443, 0x3445, 0x3447, 0x3449];
const PLANE_MODIFIER_HI: [egl::Attrib; 4] = [0x3444, 0x3446, 0x3448, 0x344A];
const PLATFORM_DEVICE_EXT: egl::Enum = 0x313F;
const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;
const DRM_DEVICE_FILE_EXT: egl::Int = 0x3233;
const TEXTURE_EXTERNAL_OES: u32 = 0x8D65;

const VERTEX: &str = "#version 300 es
out highp vec2 uv;
void main() {
    // One triangle over the whole picture: vertices (0,0), (2,0), (0,2).
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = p;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";
// Row 0 of the picture is the buffer's first row, and glReadPixels starts at row 0: no flip. Written as B G R X.
const FRAGMENT: &str = "#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision highp float;
uniform samplerExternalOES picture;
in highp vec2 uv;
out vec4 colour;
void main() {
    vec4 c = texture(picture, uv);
    colour = vec4(c.b, c.g, c.r, 1.0);
}";

/// One plane of a scanout buffer, as the card exports it.
pub struct Plane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub pitch: u32,
}

/// A scanout buffer to read through the card.
pub struct Buffer<'a> {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    /// None: the buffer carries no modifier (the driver's own layout).
    pub modifier: Option<u64>,
    pub planes: Vec<Plane<'a>>,
}

type ImageTarget = unsafe extern "system" fn(u32, *const c_void);
type QueryDevices = unsafe extern "system" fn(egl::Int, *mut *mut c_void, *mut egl::Int) -> egl::Boolean;
type QueryDeviceString = unsafe extern "system" fn(*mut c_void, egl::Int) -> *const c_char;

pub struct GpuCopy {
    egl: Egl,
    display: egl::Display,
    /// Ours, destroyed with the copy (`Drop`).
    context: egl::Context,
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    image_target: ImageTarget,
    /// The card that draws, as GL names it.
    pub renderer: String,
    /// The picture drawn into and read back, kept from one copy to the next while the size stays (ΓΝΩΣΤΑ-BUG
    /// 19/11/2026: a 4K copy took 21–22 ms on an RTX 3060; making these anew each time was part of it).
    target: Option<Target>,
}

/// A size's own texture, framebuffer and pixel-pack buffer.
struct Target {
    width: u32,
    height: u32,
    texture: glow::Texture,
    fbo: glow::Framebuffer,
    pack: glow::Buffer,
}

impl GpuCopy {
    /// EGL on the card behind `card` (/dev/dri/cardN), made current on this thread.
    pub fn new(card: &Path) -> Result<Self> {
        // SAFETY: libEGL is the system's own EGL library.
        let egl = unsafe { Egl::load_required() }.map_err(|e| anyhow!("no EGL library: {e}"))?;
        let display = display_for(&egl, card)?;
        egl.initialize(display).context("eglInitialize")?;
        egl.bind_api(egl::OPENGL_ES_API).context("eglBindAPI")?;
        // EGL_KHR_no_config_context and EGL_KHR_surfaceless_context: no window, no surface.
        // SAFETY: a null config is EGL_NO_CONFIG_KHR.
        let no_config = unsafe { egl::Config::from_ptr(std::ptr::null_mut()) };
        let context = egl
            .create_context(display, no_config, None, &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE])
            .context("an OpenGL ES 3 context")?;
        egl.make_current(display, None, None, Some(context)).context("eglMakeCurrent")?;
        // SAFETY: the context is current; names are looked up through EGL.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
            })
        };
        let target = egl.get_proc_address("glEGLImageTargetTexture2DOES").context("no GL_OES_EGL_image")?;
        // SAFETY: GL_OES_EGL_image's glEGLImageTargetTexture2DOES(GLenum, GLeglImageOES).
        let image_target: ImageTarget = unsafe { std::mem::transmute::<extern "system" fn(), ImageTarget>(target) };
        // SAFETY: GL calls on the current context.
        unsafe {
            let program = program(&gl)?;
            let vao = gl.create_vertex_array().map_err(|e| anyhow!("vertex array: {e}"))?;
            let renderer = gl.get_parameter_string(glow::RENDERER);
            Ok(Self { egl, display, context, gl, program, vao, image_target, renderer, target: None })
        }
    }

    /// The buffer drawn by the card into a plain picture and read back (4 bytes a pixel, B G R X, top row first).
    pub fn copy(&mut self, buf: &Buffer) -> Result<Frame> {
        let mut attrs: Vec<egl::Attrib> = vec![
            egl::WIDTH as egl::Attrib,
            buf.width as egl::Attrib,
            egl::HEIGHT as egl::Attrib,
            buf.height as egl::Attrib,
            LINUX_DRM_FOURCC_EXT,
            buf.fourcc as egl::Attrib,
        ];
        for (i, p) in buf.planes.iter().enumerate().take(4) {
            attrs.extend([PLANE_FD[i], p.fd.as_raw_fd() as egl::Attrib, PLANE_OFFSET[i], p.offset as egl::Attrib,
                          PLANE_PITCH[i], p.pitch as egl::Attrib]);
            if let Some(m) = buf.modifier {
                attrs.extend([PLANE_MODIFIER_LO[i], (m & 0xffff_ffff) as egl::Attrib, PLANE_MODIFIER_HI[i],
                              (m >> 32) as egl::Attrib]);
            }
        }
        attrs.push(egl::ATTRIB_NONE);
        // SAFETY: no client buffer and no context for a dma-buf image.
        let image = self
            .egl
            .create_image(self.display, unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) }, LINUX_DMA_BUF_EXT,
                          unsafe { egl::ClientBuffer::from_ptr(std::ptr::null_mut()) }, &attrs)
            .map_err(|e| anyhow!("the card does not take this buffer ({e})"))?;
        // SAFETY: GL calls on the current context; the image lives until destroyed below.
        let result = unsafe { self.draw(image.as_ptr(), buf.width, buf.height) };
        let _ = self.egl.destroy_image(self.display, image);
        result
    }

    /// The texture, framebuffer and pack buffer for a `w`×`h` picture: the ones kept, or new ones (the old go).
    unsafe fn target(&mut self, w: u32, h: u32) -> Result<(glow::Framebuffer, glow::Buffer)> {
        if let Some(t) = &self.target
            && (t.width, t.height) == (w, h)
        {
            return Ok((t.fbo, t.pack));
        }
        let gl = &self.gl;
        // SAFETY (whole body): GL calls on the current context.
        unsafe {
            if let Some(old) = self.target.take() {
                gl.delete_framebuffer(old.fbo);
                gl.delete_texture(old.texture);
                gl.delete_buffer(old.pack);
            }
            let texture = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA,
                            glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            let fbo = gl.create_framebuffer().map_err(|e| anyhow!("{e}"))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let complete = gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let pack = gl.create_buffer().map_err(|e| anyhow!("{e}"))?;
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
            gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, (w as usize * h as usize * 4) as i32, glow::STREAM_READ);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            if !complete {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(texture);
                gl.delete_buffer(pack);
                bail!("the card cannot draw into a plain picture of {w}x{h}");
            }
            self.target = Some(Target { width: w, height: h, texture, fbo, pack });
            Ok((fbo, pack))
        }
    }

    unsafe fn draw(&mut self, image: *const c_void, w: u32, h: u32) -> Result<Frame> {
        // SAFETY: GL calls on the current context.
        let (fbo, pack) = unsafe { self.target(w, h)? };
        let gl = &self.gl;
        let size = w as usize * h as usize * 4;
        // SAFETY (whole body): GL calls on the current context, the source texture deleted before return; the
        // mapped range is read only while mapped.
        unsafe {
            let source = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(TEXTURE_EXTERNAL_OES, Some(source));
            (self.image_target)(TEXTURE_EXTERNAL_OES, image);
            for p in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(TEXTURE_EXTERNAL_OES, p, glow::NEAREST as i32);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.viewport(0, 0, w as i32, h as i32);
            gl.use_program(Some(self.program));
            gl.uniform_1_i32(gl.get_uniform_location(self.program, "picture").as_ref(), 0);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            // Into the card's own pack buffer (the copy to memory is the card's work), then one read of it.
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pack));
            gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::BufferOffset(0));
            let mut data: Vec<u8> = Vec::with_capacity(size);
            let mapped = gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, size as i32, glow::MAP_READ_BIT);
            let read = !mapped.is_null();
            if read {
                // No zeroing first: every byte is written here (33 MB a 4K picture).
                std::ptr::copy_nonoverlapping(mapped, data.as_mut_ptr(), size);
                data.set_len(size);
                gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            let error = gl.get_error();
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_texture(source);
            if !read {
                bail!("the card's picture could not be read (GL error {error:#x})");
            }
            if error != glow::NO_ERROR {
                bail!("the card's drawing failed (GL error {error:#x})");
            }
            Ok(Frame { width: w, height: h, stride: w as usize * 4, data })
        }
    }
}

/// The copy's context and pictures go with it (03/12/2026). Every picture for the computers' list (the work port's
/// thumbnail) opens a card of its own, and so a copy of its own: without this each one left its EGL context
/// behind. On NVIDIA (RTX 3060, 4 screens) the agent grew ~4.5 GB an hour while an app showed the list: 2000
/// mappings of /dev/nvidiactl and 986 sync files after 4 hours, and the desktop's swap full.
impl Drop for GpuCopy {
    fn drop(&mut self) {
        // The context current here (it may have been made on this thread, or not: the GL objects need it).
        let _ = self.egl.make_current(self.display, None, None, Some(self.context));
        // SAFETY: GL calls on our own context, current above; nothing of it is used after this.
        unsafe {
            if let Some(t) = self.target.take() {
                self.gl.delete_framebuffer(t.fbo);
                self.gl.delete_texture(t.texture);
                self.gl.delete_buffer(t.pack);
            }
            self.gl.delete_program(self.program);
            self.gl.delete_vertex_array(self.vao);
        }
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        // Not eglTerminate: the display is this process's one for the card, which the picture connection's own
        // copy may be using on another thread.
    }
}

/// The EGL display of the card behind `card`, or Mesa's surfaceless one.
fn display_for(egl: &Egl, card: &Path) -> Result<egl::Display> {
    let wanted = std::fs::canonicalize(card).unwrap_or_else(|_| card.to_owned());
    if let (Some(query), Some(name)) = (egl.get_proc_address("eglQueryDevicesEXT"), egl.get_proc_address("eglQueryDeviceStringEXT")) {
        // SAFETY: EGL_EXT_device_enumeration's and EGL_EXT_device_query's own signatures.
        let (query, name) = unsafe {
            (std::mem::transmute::<extern "system" fn(), QueryDevices>(query),
             std::mem::transmute::<extern "system" fn(), QueryDeviceString>(name))
        };
        let mut devices = [std::ptr::null_mut::<c_void>(); 16];
        let mut count: egl::Int = 0;
        // SAFETY: room for 16 devices.
        if unsafe { query(16, devices.as_mut_ptr(), &mut count) } == egl::TRUE {
            for &device in &devices[..count.max(0) as usize] {
                // SAFETY: a device EGL gave; the string is EGL's (null when it has no DRM device file).
                let file = unsafe { name(device, DRM_DEVICE_FILE_EXT) };
                if file.is_null() {
                    continue;
                }
                let file = unsafe { CStr::from_ptr(file) }.to_string_lossy().into_owned();
                if std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone().into()) == wanted {
                    // SAFETY: EGL_PLATFORM_DEVICE_EXT takes the device as its native display.
                    if let Ok(d) = unsafe { egl.get_platform_display(PLATFORM_DEVICE_EXT, device, &[egl::ATTRIB_NONE]) } {
                        return Ok(d);
                    }
                }
            }
        }
    }
    // SAFETY: the surfaceless platform takes no native display.
    unsafe { egl.get_platform_display(PLATFORM_SURFACELESS_MESA, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE]) }
        .map_err(|e| anyhow!("no EGL display for {} ({e})", card.display()))
}

/// SAFETY: needs a current context.
unsafe fn program(gl: &glow::Context) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program().map_err(|e| anyhow!("{e}"))?;
        let mut shaders = Vec::new();
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind).map_err(|e| anyhow!("{e}"))?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                bail!("shader: {}", gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            bail!("program: {}", gl.get_program_info_log(program));
        }
        for s in shaders {
            gl.detach_shader(program, s);
            gl.delete_shader(s);
        }
        Ok(program)
    }
}
