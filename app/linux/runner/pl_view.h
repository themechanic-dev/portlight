#ifndef PL_VIEW_H_
#define PL_VIEW_H_

#include <flutter_linux/flutter_linux.h>

// The remote screens on the graphics card (M3): one texture per remote screen, fed with the decoder's YUV
// planes from libpl_client.so and turned into colour by a shader. Dart asks for them on the
// "portlight/view" channel: texture(session, surface) -> texture id, release(session), fullscreen(on).
void pl_view_register(FlPluginRegistrar* registrar);

#endif  // PL_VIEW_H_
