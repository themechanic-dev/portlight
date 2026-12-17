#ifndef RUNNER_PL_GL_H_
#define RUNNER_PL_GL_H_

// Flutter's Linux engine draws the window's picture from texture unit 0 even when another unit is active, and
// with the sampler object Skia left there (pl_gl.cc). Call once, first thing in main(), before any OpenGL.
void pl_gl_draw_from_unit_zero();

// Whether the current OpenGL context has sampler objects (OpenGL 3.3, OpenGL ES 3.0).
bool pl_gl_has_samplers();

#endif  // RUNNER_PL_GL_H_
