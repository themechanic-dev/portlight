package store.themechanic.portlight

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import java.io.File

/**
 * Recordings (M14, his choice 26/11/2026: «A · Record + Claude»). The core writes them into the app's cache while
 * recording; when one ends they go into the phone's Movies/Portlight, where the Gallery shows them. No permission
 * is asked: an app may add its own videos to Movies.
 */
object Recordings {
    private const val FOLDER = "Portlight"

    /** Where the core writes them first. */
    fun dir(context: Context): String = File(context.cacheDir, "recordings").apply { mkdirs() }.absolutePath

    /**
     * The files into Movies/Portlight, then gone from the cache; with no files given, everything left in the cache
     * (a recording the app did not end: it closed, or the phone turned off). Where each went: a content URI, or
     * (Android 8 and 9) a path in the app's own Movies folder.
     */
    /** Whether there is a recording to save: the ones given, or (none given) those left in the cache. */
    fun waiting(context: Context, paths: List<String>): Boolean =
        paths.isNotEmpty() || (File(dir(context)).listFiles { f -> f.isFile && f.name.endsWith(".mp4") }?.isNotEmpty() ?: false)

    fun save(context: Context, paths: List<String>): List<String> {
        val files = paths.map { File(it) }.ifEmpty {
            File(dir(context)).listFiles { f -> f.isFile && f.name.endsWith(".mp4") }?.toList() ?: emptyList()
        }
        val saved = mutableListOf<String>()
        for (f in files) {
            if (!f.isFile) continue
            try {
                saved.add(saveOne(context, f))
                f.delete()
            } catch (e: Exception) {
                android.util.Log.w("portlight", "recordings: cannot put ${f.name} in Movies: $e")
            }
        }
        return saved
    }

    private fun saveOne(context: Context, f: File): String {
        if (Build.VERSION.SDK_INT < 29) {
            // Android 8 and 9: Movies/Portlight with the storage permission, which the gallery shows; without it the
            // app's own Movies folder (ΓΝΩΣΤΑ-BUG 28/11/2026).
            val public = OldStorage.allowed(context)
            @Suppress("DEPRECATION")
            val movies = if (public) Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_MOVIES)
                         else context.getExternalFilesDir(Environment.DIRECTORY_MOVIES) ?: context.filesDir
            val base = File(movies, FOLDER)
            base.mkdirs()
            var target = File(base, f.name)
            var n = 1
            while (target.exists()) target = File(base, numbered(f.name, n++))
            f.copyTo(target)
            // The gallery's address of it, which «Show» opens.
            return (if (public) OldStorage.scan(context, target, "video/mp4") else null) ?: target.absolutePath
        }
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, f.name)
            put(MediaStore.MediaColumns.MIME_TYPE, "video/mp4")
            put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_MOVIES + "/" + FOLDER)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        val uri = resolver.insert(collection, values) ?: throw IllegalStateException("Movies did not take it")
        try {
            resolver.openOutputStream(uri)?.use { out -> f.inputStream().use { it.copyTo(out) } }
                ?: throw IllegalStateException("Movies did not open it")
            resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            resolver.delete(uri, null, null)
            throw e
        }
        return uri.toString()
    }

    /** «name (1).mp4», as the core names them. */
    private fun numbered(name: String, n: Int): String {
        val dot = name.lastIndexOf('.')
        return if (dot > 0) "${name.substring(0, dot)} ($n)${name.substring(dot)}" else "$name ($n)"
    }

    /** A saved recording in the phone's video player (Android asks which, if there are several). */
    fun show(context: Context, where: String) {
        if (!where.startsWith("content://")) return // Android 8 and 9: in the app's own folder, not to be opened
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(Uri.parse(where), "video/mp4")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            context.startActivity(intent)
        } catch (e: Exception) {
            android.util.Log.w("portlight", "recordings: no player: $e")
        }
    }
}
