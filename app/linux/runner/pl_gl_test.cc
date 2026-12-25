// The test of pl_gl.cc (ΓΝΩΣΤΑ-BUG 04/12/2026, «Send files here» filling the window): OpenGL ES 3 without a
// window, through Mesa's surfaceless platform. scripts/build.sh builds it into out/bin/pl-gl-test; it runs in a
// test VM (never on the desktop). Exit 0 = passed.
//
// It draws the way Flutter's Linux engine puts a frame in the window when glBlitFramebuffer is not used
// (fl_compositor_opengl.cc, composite_layer): the frame's texture bound on the active unit, a shader whose sampler
// is never set, so it reads unit 0, and whatever sampler object Skia left there. Each case is drawn first without
// the fix, to show it goes wrong the way the window did, then with it.

#include <epoxy/egl.h>
#include <epoxy/gl.h>

#include <cstdint>
#include <cstdio>
#include <initializer_list>

#include "pl_gl.h"

namespace {

int failures = 0;

void check(bool ok, const char* when, const char* what) {
  std::printf("%s %s: %s\n", ok ? "ok  " : "FAIL", when, what);
  if (!ok) failures++;
}

// 2x2 of one colour, no mipmaps, as the engine's frame textures (fl_framebuffer.cc): a sampler asking for mipmaps
// makes it incomplete (a 1x1 one would be complete with its one level).
GLuint make_texture(uint8_t r, uint8_t g, uint8_t b) {
  GLuint t = 0;
  glGenTextures(1, &t);
  glBindTexture(GL_TEXTURE_2D, t);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  uint8_t pixels[16];
  for (int i = 0; i < 4; i++) {
    pixels[i * 4] = r;
    pixels[i * 4 + 1] = g;
    pixels[i * 4 + 2] = b;
    pixels[i * 4 + 3] = 255;
  }
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
  return t;
}

GLuint compile(GLenum kind, const char* source) {
  GLuint s = glCreateShader(kind);
  glShaderSource(s, 1, &source, nullptr);
  glCompileShader(s);
  GLint ok = GL_FALSE;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  if (!ok) {
    char log[512] = {0};
    glGetShaderInfoLog(s, sizeof(log), nullptr, log);
    std::printf("shader: %s\n", log);
  }
  return s;
}

GLint get(GLenum what) {
  GLint v = -1;
  glGetIntegerv(what, &v);
  return v;
}

// What is on @unit, put back as it was active.
GLint on_unit(GLenum unit, GLenum what) {
  GLint active = get(GL_ACTIVE_TEXTURE);
  glActiveTexture(unit);
  GLint v = get(what);
  glActiveTexture(static_cast<GLenum>(active));
  return v;
}

struct Rgb {
  uint8_t r, g, b;
  bool operator==(const Rgb& o) const { return r == o.r && g == o.g && b == o.b; }
};

const Rgb kRed{255, 0, 0}, kGreen{0, 255, 0}, kBlack{0, 0, 0};

GLuint red = 0, green = 0, mipmap_sampler = 0;
GLenum last_unit = GL_TEXTURE0;

// As in main.cc, pl_gl_draw_from_unit_zero() runs before any OpenGL, while libepoxy's glDrawArrays is still its
// resolver: the pass without the fix draws with the driver's own glDrawArrays, the pass with it through libepoxy.
using DrawArrays = void(EPOXY_CALLSPEC*)(GLenum mode, GLint first, GLsizei count);
DrawArrays driver_draw = nullptr, installed = nullptr;

void draw(bool fixed) {
  if (fixed) {
    glDrawArrays(GL_TRIANGLES, 0, 3);
  } else {
    driver_draw(GL_TRIANGLES, 0, 3);
  }
}

// The GL state Skia may leave, then the engine's own steps: the frame bound on the active unit and drawn. The
// colour drawn in the middle of the 4x4 target, cleared to blue first.
Rgb composite(bool fixed, GLenum active, GLuint on_unit0, GLuint sampler_on_unit0) {
  for (GLenum unit : {static_cast<GLenum>(GL_TEXTURE0), last_unit}) {
    glActiveTexture(unit);
    glBindTexture(GL_TEXTURE_2D, 0);
  }
  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_2D, on_unit0);
  glBindSampler(0, sampler_on_unit0);
  glActiveTexture(active);
  glBindTexture(GL_TEXTURE_2D, green);  // fl_compositor_opengl.cc: glBindTexture(GL_TEXTURE_2D, texture_id)
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  draw(fixed);
  uint8_t px[4] = {0, 0, 0, 0};
  glReadPixels(2, 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
  std::printf("     drawn: %d,%d,%d\n", px[0], px[1], px[2]);
  return Rgb{px[0], px[1], px[2]};
}

void cases(bool fixed) {
  const char* when = fixed ? "with the fix" : "without the fix";

  // The bug of 04/12: Skia's last unit active (an upload), its own texture on unit 0.
  Rgb drawn = composite(fixed, last_unit, red, 0);
  if (fixed) {
    check(drawn == kGreen, when, "Skia's last unit active: the frame is drawn");
    check(get(GL_ACTIVE_TEXTURE) == static_cast<GLint>(last_unit), when, "  and that unit is active again after it");
    check(on_unit(GL_TEXTURE0, GL_TEXTURE_BINDING_2D) == static_cast<GLint>(red), when,
          "  and unit 0 has Skia's texture again");
    check(on_unit(last_unit, GL_TEXTURE_BINDING_2D) == static_cast<GLint>(green), when,
          "  and the frame is still on the active unit");
  } else {
    check(drawn == kRed, when, "Skia's last unit active: Skia's texture on unit 0 is drawn instead (the bug)");
  }

  // Skia's sampler object on unit 0, asking for mipmaps the frame does not have.
  drawn = composite(fixed, GL_TEXTURE0, 0, mipmap_sampler);
  if (fixed) {
    check(drawn == kGreen, when, "a mipmap sampler of Skia's on unit 0: the frame is drawn");
    check(on_unit(GL_TEXTURE0, GL_SAMPLER_BINDING) == static_cast<GLint>(mipmap_sampler), when,
          "  and the sampler is on unit 0 again after it");
  } else {
    check(drawn == kBlack, when, "a mipmap sampler of Skia's on unit 0: the frame is drawn black");
  }

  // Both at once.
  drawn = composite(fixed, last_unit, red, mipmap_sampler);
  if (fixed) {
    check(drawn == kGreen, when, "Skia's last unit active and its mipmap sampler on unit 0: the frame is drawn");
    check(on_unit(GL_TEXTURE0, GL_SAMPLER_BINDING) == static_cast<GLint>(mipmap_sampler) &&
              on_unit(GL_TEXTURE0, GL_TEXTURE_BINDING_2D) == static_cast<GLint>(red) &&
              get(GL_ACTIVE_TEXTURE) == static_cast<GLint>(last_unit),
          when, "  and unit 0, its sampler and the active unit are as they were");
  } else {
    check(!(drawn == kGreen), when, "Skia's last unit active and its mipmap sampler on unit 0: not the frame");
  }

  // Nothing of Skia's in the way: the same either way.
  drawn = composite(fixed, GL_TEXTURE0, 0, 0);
  check(drawn == kGreen, when, "unit 0 active, no sampler: the frame is drawn");
  check(get(GL_ACTIVE_TEXTURE) == GL_TEXTURE0 && on_unit(GL_TEXTURE0, GL_TEXTURE_BINDING_2D) == static_cast<GLint>(green),
        when, "  and nothing moved");

  // Another unit active with no texture on it: unit 0's is drawn, as before (nothing to move).
  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_2D, red);
  glBindSampler(0, 0);
  glActiveTexture(GL_TEXTURE5);
  glBindTexture(GL_TEXTURE_2D, 0);
  draw(fixed);
  uint8_t px[4] = {0, 0, 0, 0};
  glReadPixels(2, 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
  check(Rgb{px[0], px[1], px[2]} == kRed && get(GL_ACTIVE_TEXTURE) == GL_TEXTURE5, when,
        "an active unit with no texture: unit 0's is drawn and that unit stays active");

  check(glGetError() == GL_NO_ERROR, when, "no OpenGL error");
  if (fixed) check(epoxy_glDrawArrays == installed, when, "libepoxy's glDrawArrays is still ours after every draw");
}

}  // namespace

int main() {
  // As main.cc: first thing, before any OpenGL.
  pl_gl_draw_from_unit_zero();
  installed = epoxy_glDrawArrays;
  if (!epoxy_has_egl_extension(EGL_NO_DISPLAY, "EGL_MESA_platform_surfaceless")) {
    std::printf("FAIL no surfaceless EGL (Mesa)\n");
    return 2;
  }
  EGLDisplay display = eglGetPlatformDisplayEXT(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, nullptr);
  if (display == EGL_NO_DISPLAY || !eglInitialize(display, nullptr, nullptr)) {
    std::printf("FAIL EGL display\n");
    return 2;
  }
  eglBindAPI(EGL_OPENGL_ES_API);
  // No window (EGL_SURFACE_TYPE is EGL_WINDOW_BIT unless asked): any config.
  const EGLint config_attributes[] = {EGL_SURFACE_TYPE, 0, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_NONE};
  EGLConfig config = nullptr;
  EGLint configs = 0;
  if (!eglChooseConfig(display, config_attributes, &config, 1, &configs) || configs < 1) {
    std::printf("FAIL EGL config\n");
    return 2;
  }
  const EGLint context_attributes[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE};
  EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, context_attributes);
  if (context == EGL_NO_CONTEXT || !eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context)) {
    std::printf("FAIL EGL context\n");
    return 2;
  }
  std::printf("OpenGL: %s · %s · %s\n", glGetString(GL_VENDOR), glGetString(GL_RENDERER), glGetString(GL_VERSION));
  driver_draw = reinterpret_cast<DrawArrays>(eglGetProcAddress("glDrawArrays"));
  if (driver_draw == nullptr) {
    std::printf("FAIL no glDrawArrays from EGL\n");
    return 2;
  }
  if (!pl_gl_has_samplers()) {
    std::printf("FAIL no sampler objects in an OpenGL ES 3 context\n");
    return 2;
  }

  // The target: 4x4, as the window's frame.
  GLuint target = 0, framebuffer = 0;
  glGenTextures(1, &target);
  glBindTexture(GL_TEXTURE_2D, target);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
  glGenFramebuffers(1, &framebuffer);
  glBindFramebuffer(GL_FRAMEBUFFER, framebuffer);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, target, 0);
  glViewport(0, 0, 4, 4);

  // As the engine's shader: one sampler, never set, so unit 0.
  GLuint program = glCreateProgram();
  glAttachShader(program, compile(GL_VERTEX_SHADER,
                                  "#version 300 es\n"
                                  "void main() {\n"
                                  "  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));\n"
                                  "  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);\n"
                                  "}\n"));
  glAttachShader(program, compile(GL_FRAGMENT_SHADER,
                                  "#version 300 es\n"
                                  "precision mediump float;\n"
                                  "uniform sampler2D frame;\n"
                                  "out vec4 colour;\n"
                                  "void main() { colour = texture(frame, vec2(0.5)); }\n"));
  glLinkProgram(program);
  glUseProgram(program);
  GLuint vao = 0;
  glGenVertexArrays(1, &vao);
  glBindVertexArray(vao);

  // Red: a texture of Skia's. Green: the frame. Skia's uploads go through its last unit.
  red = make_texture(255, 0, 0);
  green = make_texture(0, 255, 0);
  last_unit = GL_TEXTURE0 + static_cast<GLenum>(get(GL_MAX_TEXTURE_IMAGE_UNITS) - 1);
  glGenSamplers(1, &mipmap_sampler);
  glSamplerParameteri(mipmap_sampler, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
  glSamplerParameteri(mipmap_sampler, GL_TEXTURE_MAG_FILTER, GL_LINEAR);

  cases(false);
  cases(true);

  eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglDestroyContext(display, context);
  eglTerminate(display);
  std::printf("%s: %d failed\n", failures == 0 ? "PASS" : "FAIL", failures);
  return failures == 0 ? 0 : 1;
}
