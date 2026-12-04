package store.themechanic.portlight

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.os.Build
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Android 8 and 9 (ΓΝΩΣΤΑ-BUG 28/11/2026): files and recordings go into the phone's own Downloads and Movies only
 * with the storage permission (Android 10 and later need none: MediaStore). Asked once, by `MainActivity`, the
 * first time something is saved; without it they stay in the app's own folders.
 */
object OldStorage {
    fun allowed(context: Context): Boolean =
        Build.VERSION.SDK_INT >= 29 ||
            context.checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED

    /** The gallery and the Files app learn of [f]; its content:// address (null when it did not come in 5 s). */
    fun scan(context: Context, f: File, mime: String?): String? {
        val done = CountDownLatch(1)
        var address: String? = null
        MediaScannerConnection.scanFile(context, arrayOf(f.absolutePath), mime?.let { arrayOf(it) }) { _, uri ->
            address = uri?.toString()
            done.countDown()
        }
        done.await(5, TimeUnit.SECONDS)
        return address
    }
}
