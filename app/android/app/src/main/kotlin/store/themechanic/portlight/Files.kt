package store.themechanic.portlight

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.provider.OpenableColumns
import java.io.File

/**
 * The owner's files on Android (M12, 26/11/2026): what the app sends (picked with Android's own window, or shared
 * from another app) and what it takes from a computer (into the phone's Downloads). No permission is asked:
 * Android's file window and Share give access to what the user chose, and Downloads takes files from any app
 * since Android 10.
 *
 * A file goes to the core as an open descriptor ("fd", which the core takes and closes), with its name and size.
 * One whose size nobody knows (a stream from another app) is copied into the app's cache first: the computer is
 * told a file's size before its bytes.
 */
object Files {
    /** The files shared with Portlight that the app has not taken yet (Share → Portlight). */
    private val shared = mutableListOf<Map<String, Any>>()

    @Synchronized
    fun keepShared(items: List<Map<String, Any>>) {
        shared.addAll(items)
    }

    @Synchronized
    fun takeShared(): List<Map<String, Any>> = shared.toList().also { shared.clear() }

    /** Each chosen file, open: {"fd", "name", "size"}, or {"path", "name", "size"} for one copied first. */
    fun open(context: Context, uris: List<Uri>): List<Map<String, Any>> = uris.mapNotNull { uri ->
        try {
            openOne(context, uri)
        } catch (e: Exception) {
            android.util.Log.w("portlight", "files: cannot open $uri: $e")
            null
        }
    }

    private fun openOne(context: Context, uri: Uri): Map<String, Any>? {
        val resolver = context.contentResolver
        var name = uri.lastPathSegment?.substringAfterLast('/') ?: "file"
        var size = -1L
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                c.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 }?.let { i -> c.getString(i)?.let { name = it } }
                c.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !c.isNull(it) }?.let { size = c.getLong(it) }
            }
        }
        val pfd = resolver.openFileDescriptor(uri, "r") ?: return null
        // A real file: its own size wins (the column may be stale). Read before the descriptor is handed over:
        // after detachFd() it says -1 (26/11/2026, the test: «-1 B», an empty file would have gone).
        val own = pfd.statSize
        if (own >= 0) {
            return mapOf("fd" to pfd.detachFd(), "name" to name, "size" to own)
        }
        // A stream: into the cache, then sent from there.
        val dir = File(context.cacheDir, "outgoing").apply { mkdirs() }
        val copy = File.createTempFile("share-", ".part", dir)
        ParcelFileDescriptor.AutoCloseInputStream(pfd).use { input -> copy.outputStream().use { input.copyTo(it) } }
        return mapOf("path" to copy.absolutePath, "name" to name, "size" to copy.length(), "temporary" to true)
    }

    /** Descriptors the app will not send after all (the owner said no): closed. */
    fun close(fds: List<Int>) {
        for (fd in fds) {
            try {
                ParcelFileDescriptor.adoptFd(fd).close()
            } catch (_: Exception) {
            }
        }
    }

    /** Where files taken from a computer arrive first: the app's cache (the core writes them there). */
    fun incoming(context: Context): String = File(context.cacheDir, "incoming").apply { mkdirs() }.absolutePath

    /**
     * Everything in `dir` (files taken from a computer) into the phone's Downloads, folders kept, then gone from
     * the cache. Android gives a name already there a new one («name (1).ext»). The names as they went.
     */
    /** Whether `dir` holds a file to save (a part still coming does not count). */
    fun waiting(dir: String): Boolean =
        File(dir).walkTopDown().any { it.isFile && !it.name.endsWith(".portlight-part") }

    fun saveToDownloads(context: Context, dir: String): List<String> {
        val root = File(dir)
        val saved = mutableListOf<String>()
        root.walkTopDown().filter { it.isFile && !it.name.endsWith(".portlight-part") }.forEach { f ->
            val below = f.parentFile?.relativeTo(root)?.path?.takeIf { it.isNotEmpty() }
            try {
                saved.add(saveOne(context, f, below))
                f.delete()
            } catch (e: Exception) {
                android.util.Log.w("portlight", "files: cannot put ${f.name} in Downloads: $e")
            }
        }
        // The transfer's own folder in the cache goes too, once empty (a cancelled one left it, the test 26/11/2026).
        root.walkBottomUp().filter { it.isDirectory }.forEach { it.delete() }
        return saved
    }

    private fun saveOne(context: Context, f: File, below: String?): String {
        if (Build.VERSION.SDK_INT < 29) {
            // Android 8 and 9: the phone's Downloads with the storage permission (asked once, ΓΝΩΣΤΑ-BUG 28/11/2026);
            // without it the app's own Downloads folder, which needs none.
            val public = OldStorage.allowed(context)
            @Suppress("DEPRECATION")
            val base = if (public) Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                       else context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: context.filesDir
            val to = File(if (below == null) base else File(base, below), f.name)
            to.parentFile?.mkdirs()
            var target = to
            var n = 1
            while (target.exists()) target = File(to.parentFile, numbered(f.name, n++))
            f.copyTo(target)
            if (public) {
                OldStorage.scan(context, target, null)
                listInDownloads(context, target)
            }
            return target.name
        }
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, f.name)
            put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + (below?.let { "/$it" } ?: ""))
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val collection = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        val uri = resolver.insert(collection, values) ?: throw IllegalStateException("Downloads did not take it")
        try {
            resolver.openOutputStream(uri)?.use { out -> f.inputStream().use { it.copyTo(out) } }
                ?: throw IllegalStateException("Downloads did not open it")
            resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            resolver.delete(uri, null, null)
            throw e
        }
        var name = f.name
        resolver.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0)?.let { name = it }
        }
        return name
    }

    /**
     * Android 9: the Downloads app lists only what the download manager knows, so «Show» opened it without the
     * file (29/11/2026, Note 8). The file is told to it, with no notification of its own.
     */
    private fun listInDownloads(context: Context, f: File) {
        try {
            val mime = android.webkit.MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(f.extension.lowercase()) ?: "application/octet-stream"
            val dm = context.getSystemService(Context.DOWNLOAD_SERVICE) as android.app.DownloadManager
            @Suppress("DEPRECATION")
            dm.addCompletedDownload(f.name, "Portlight", true, mime, f.absolutePath, f.length(), false)
        } catch (e: Exception) {
            android.util.Log.w("portlight", "files: ${f.name} is in Downloads, but not in its list: $e")
        }
    }

    /** «report (1).pdf», as the core names them (`pl_proto::numbered`). */
    private fun numbered(name: String, n: Int): String {
        val dot = name.lastIndexOf('.')
        return if (dot > 0 && dot + 1 < name.length) "${name.substring(0, dot)} ($n)${name.substring(dot)}" else "$name ($n)"
    }

    /** The phone's Downloads, where the files went. */
    fun showDownloads(context: Context) {
        val intents = listOf(
            Intent(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS),
            Intent(Intent.ACTION_VIEW).setType("resource/folder"),
        )
        for (intent in intents) {
            try {
                context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                return
            } catch (_: Exception) {
            }
        }
    }

    /** The URIs another app shares (one, or several). */
    fun urisOf(intent: Intent): List<Uri> {
        val out = mutableListOf<Uri>()
        if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)?.let { out.add(it) }
            intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)?.let { out.addAll(it) }
        } else {
            @Suppress("DEPRECATION")
            when (val extra = intent.extras?.get(Intent.EXTRA_STREAM)) {
                is Uri -> out.add(extra)
                is ArrayList<*> -> extra.filterIsInstance<Uri>().forEach { out.add(it) }
            }
        }
        intent.clipData?.let { clip -> for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let { out.add(it) } }
        return out.distinct()
    }
}
