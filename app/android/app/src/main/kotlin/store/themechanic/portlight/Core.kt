package store.themechanic.portlight

import android.content.Context
import android.view.Surface

/**
 * The app core (Rust, libpl_client.so), for what only Kotlin can hand it: the textures of the remote screens
 * (M10, 20/11/2026). Dart uses the same library through dart:ffi; the system loads it once.
 */
object Core {
    init {
        // Loading it here also sends the core's log lines to the Android log (tag "portlight").
        System.loadLibrary("pl_client")
    }

    /** Loads the core, if not yet, and gives it the app's context (the sound needs it). */
    fun load(context: Context) = init(context.applicationContext)

    @JvmStatic
    private external fun init(context: Context)

    /** The hardware decoder of `surface` in `session` draws into `target` from now on; 1 when it could. */
    @JvmStatic
    external fun attach(session: Long, surface: Int, target: Surface?): Int

    /** The texture of `surface` in `session` is gone. */
    @JvmStatic
    external fun detach(session: Long, surface: Int)
}
