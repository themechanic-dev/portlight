package store.themechanic.portlight

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import androidx.browser.customtabs.CustomTabsClient
import androidx.browser.customtabs.CustomTabsIntent
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import io.flutter.view.TextureRegistry

/**
 * Portlight for Android (M10, 20/11/2026): the plumbing under the same Flutter app as on Linux and Windows.
 * The channel "portlight/view" does here what the Linux and Windows runners do there: the app's folders,
 * the sign-in page, full screen, and (with the screens) the textures.
 */
class MainActivity : FlutterActivity() {
    private var pendingUrl: String? = null
    private var pendingMicrophone: MethodChannel.Result? = null
    private var pendingPick: MethodChannel.Result? = null
    private var channel: MethodChannel? = null

    /** The remote screens' textures: (session, surface) → the texture the hardware decoder draws into. */
    private val textures = mutableMapOf<Pair<Long, Int>, TextureRegistry.SurfaceProducer>()

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // The core first, before Dart opens it: its log lines go to the Android log from the start.
        Core.load(this)
        val channel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "portlight/view")
        this.channel = channel
        // «Disconnect» in the notification: the app ends its connections (and the notification goes with them).
        LinkService.onDisconnect = { channel.invokeMethod("disconnect", null) }
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                // Where the app keeps its files and finds its libraries, and this phone's name.
                "places" -> result.success(
                    mapOf(
                        "files" to filesDir.absolutePath,
                        "libs" to applicationInfo.nativeLibraryDir,
                        "device" to deviceName(),
                    )
                )
                "openUrl" -> {
                    val url = call.argument<String>("url") ?: ""
                    if (call.argument<Boolean>("signIn") == true) openSignIn(url) else openUrl(url)
                    result.success(null)
                }
                // The notification that keeps the tailnet reachable in the background; no text = none.
                "link" -> {
                    link(call.argument<String>("text"), call.argument<Boolean>("connected") == true)
                    result.success(null)
                }
                // The microphone: true when Portlight may use it (Android asks the user the first time).
                "askMicrophone" -> {
                    if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                        result.success(true)
                    } else if (pendingMicrophone != null) {
                        result.success(false)
                    } else {
                        pendingMicrophone = result
                        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), ASK_MICROPHONE)
                    }
                }
                "fullscreen" -> {
                    fullscreen(call.argument<Boolean>("on") == true)
                    result.success(null)
                }
                // The app is in front already when it can ask (Claude's approvals are not on Android).
                "present" -> result.success(null)
                // A new version: its file in a tab of the phone's browser, which puts it in (Phase 3).
                "openDownload" -> {
                    openDownload(call.argument<String>("url") ?: "")
                    result.success(null)
                }
                "texture" -> result.success(
                    texture(
                        flutterEngine,
                        (call.argument<Number>("session") ?: 0).toLong(),
                        call.argument<Int>("surface") ?: 0,
                        call.argument<Int>("width") ?: 1920,
                        call.argument<Int>("height") ?: 1080,
                    )
                )
                "releaseTexture" -> {
                    releaseTexture((call.argument<Number>("session") ?: 0).toLong(), call.argument<Int>("surface") ?: 0)
                    result.success(null)
                }
                // The owner's files (M12): Android's own window to choose files, several at once; each open, as
                // Files.open gives them (none: cancelled).
                "pickFiles" -> {
                    if (pendingPick != null) {
                        result.success(emptyList<Any>())
                    } else {
                        pendingPick = result
                        @Suppress("DEPRECATION")
                        startActivityForResult(
                            Intent(Intent.ACTION_OPEN_DOCUMENT)
                                .addCategory(Intent.CATEGORY_OPENABLE)
                                .setType("*/*")
                                .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true),
                            PICK_FILES,
                        )
                    }
                }
                // Files shared with Portlight from another app, not taken yet (open already).
                "takeShared" -> result.success(Files.takeShared())
                // Open files the owner decided not to send.
                "closeFiles" -> {
                    Files.close(call.argument<List<Int>>("fds") ?: emptyList())
                    result.success(null)
                }
                // Where files taken from a computer arrive first (then into Downloads with "saveDownloads").
                "downloads" -> result.success(Files.incoming(this))
                "saveDownloads" -> {
                    val dir = call.argument<String>("dir") ?: Files.incoming(this)
                    val app = applicationContext
                    val save = {
                        Thread {
                            val saved = Files.saveToDownloads(app, dir)
                            runOnUiThread { result.success(saved) }
                        }.start()
                    }
                    // Asked only when there is something to save (the start looks for leftovers too: the Note 8
                    // test, 28/11/2026, asked at the first start with nothing there).
                    if (Files.waiting(dir)) withStorage(save) else save()
                }
                "showFile" -> {
                    Files.showDownloads(this)
                    result.success(null)
                }
                // Recordings (M14): written into the cache, then into Movies/Portlight when they end.
                "recordings" -> result.success(Recordings.dir(this))
                "saveRecordings" -> {
                    val files = call.argument<List<String>>("files") ?: emptyList()
                    val app = applicationContext
                    val save = {
                        Thread {
                            val saved = Recordings.save(app, files)
                            runOnUiThread { result.success(saved) }
                        }.start()
                    }
                    if (Recordings.waiting(this, files)) withStorage(save) else save()
                }
                "showRecording" -> {
                    Recordings.show(this, call.argument<String>("where") ?: "")
                    result.success(null)
                }
                // The network costs by the byte (mobile data): the list's thumbnails come less often (M13).
                "metered" -> {
                    val cm = getSystemService(android.net.ConnectivityManager::class.java)
                    result.success(cm?.isActiveNetworkMetered ?: false)
                }
                // Back on the list with computers open (M13): the app goes behind, its connections stay.
                "background" -> {
                    moveTaskToBack(true)
                    result.success(null)
                }
                // A session ends: all its textures go.
                "release" -> {
                    val session = (call.argument<Number>("session") ?: 0).toLong()
                    textures.keys.filter { it.first == session }.forEach { releaseTexture(it.first, it.second) }
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The app closed while signing in or connected: no notification is left behind.
        link(null)
    }

    /** Share → Portlight while the app runs: Dart asks which computer they go to (it takes them at its start too). */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.getBooleanExtra(SHARED, false)) channel?.invokeMethod("shared", null)
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != PICK_FILES) return
        val result = pendingPick ?: return
        pendingPick = null
        val uris = mutableListOf<Uri>()
        if (resultCode == RESULT_OK && data != null) {
            data.clipData?.let { clip -> for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let { uris.add(it) } }
            if (uris.isEmpty()) data.data?.let { uris.add(it) }
        }
        if (uris.isEmpty()) {
            result.success(emptyList<Any>())
            return
        }
        val app = applicationContext
        Thread {
            val items = Files.open(app, uris)
            runOnUiThread { result.success(items) }
        }.start()
    }

    /**
     * A remote screen's texture, of the screen's size: the core's hardware decoder for that screen draws into
     * it. Android takes the texture's surface away when the app goes to the background and gives a new one
     * when it comes back; the decoder follows (and asks the computer for a whole picture).
     */
    private fun texture(engine: FlutterEngine, session: Long, surface: Int, width: Int, height: Int): Long {
        val key = session to surface
        val producer = textures.getOrPut(key) {
            engine.renderer.createSurfaceProducer().also { p ->
                p.setCallback(object : TextureRegistry.SurfaceProducer.Callback {
                    override fun onSurfaceAvailable() {
                        Core.attach(session, surface, p.surface)
                    }

                    override fun onSurfaceCleanup() {
                        Core.detach(session, surface)
                    }
                })
            }
        }
        producer.setSize(width, height)
        Core.attach(session, surface, producer.surface)
        return producer.id()
    }

    private fun releaseTexture(session: Long, surface: Int) {
        val producer = textures.remove(session to surface) ?: return
        Core.detach(session, surface)
        producer.release()
    }

    /**
     * A new version of Portlight (Phase 3, measured 21/11/2026): the phone's own browser downloads it and puts it
     * in, over this one, with its data. Not this app: an app outside the Play Store that may install apps is
     * "potentially harmful" to Play Protect, and the same app without that permission is "safe". So: a tab of the
     * phone's default browser over the app (half the screen where the browser can), on the version's file.
     */
    private fun openDownload(url: String) {
        if (url.isEmpty()) return
        val uri = Uri.parse(url)
        try {
            val height = (resources.displayMetrics.heightPixels * 0.6).toInt()
            val tab = CustomTabsIntent.Builder()
                .setShowTitle(true)
                .setInitialActivityHeightPx(height, CustomTabsIntent.ACTIVITY_HEIGHT_ADJUSTABLE)
                .build()
            // The default browser, when it opens tabs; else the first browser that does (no "open with" list).
            CustomTabsClient.getPackageName(this, emptyList(), false)?.let { tab.intent.setPackage(it) }
            tab.intent.data = uri
            // A tab that is part of the screen is started for a result (as the browsers want it).
            @Suppress("DEPRECATION")
            startActivityForResult(tab.intent, OPEN_DOWNLOAD)
        } catch (e: Exception) {
            // No browser with tabs: the default browser itself.
            startActivity(Intent(Intent.ACTION_VIEW, uri))
        }
    }

    /** "Galaxy S22 Ultra": the name the user gave the phone, else its model. */
    private fun deviceName(): String =
        Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() } ?: Build.MODEL

    /**
     * The Tailscale sign-in page, in a Custom Tab over the app. The app has started its notification ("link")
     * just before, so that the tailnet keeps going while the page is in front; Android 13 and later ask once
     * whether Portlight may show it.
     */
    private fun openSignIn(url: String) {
        if (url.isEmpty()) return
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
            pendingUrl == null && !askedNotifications()
        ) {
            pendingUrl = url
            getPreferences(MODE_PRIVATE).edit().putBoolean("asked_notifications", true).apply()
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), ASK_NOTIFICATIONS)
            return
        }
        openUrl(url)
    }

    /** A page in a Custom Tab over the app. */
    private fun openUrl(url: String) {
        if (url.isEmpty()) return
        try {
            CustomTabsIntent.Builder().setShowTitle(true).build().launchUrl(this, Uri.parse(url))
        } catch (e: Exception) {
            // No browser with Custom Tabs: any browser.
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
        }
    }

    private fun askedNotifications() = getPreferences(MODE_PRIVATE).getBoolean("asked_notifications", false)

    /** Saves waiting for Android 8 and 9's storage answer (`OldStorage`). */
    private val pendingStorage = mutableListOf<() -> Unit>()

    /** [then] at once, or (Android 8 and 9, asked once) after the user's answer to the storage permission. */
    private fun withStorage(then: () -> Unit) {
        val asked = getPreferences(MODE_PRIVATE).getBoolean("asked_storage", false)
        if (OldStorage.allowed(this) || asked) {
            then()
            return
        }
        pendingStorage.add(then)
        if (pendingStorage.size == 1) {
            getPreferences(MODE_PRIVATE).edit().putBoolean("asked_storage", true).apply()
            requestPermissions(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), ASK_STORAGE)
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == ASK_MICROPHONE) {
            pendingMicrophone?.success(grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED)
            pendingMicrophone = null
        }
        if (requestCode == ASK_STORAGE) {
            val waiting = pendingStorage.toList()
            pendingStorage.clear()
            waiting.forEach { it() }
        }
        if (requestCode == ASK_NOTIFICATIONS) {
            val url = pendingUrl
            pendingUrl = null
            if (url != null) openUrl(url)
        }
    }

    private fun link(text: String?, connected: Boolean = false) {
        val intent = Intent(this, LinkService::class.java)
        if (text == null) {
            stopService(intent)
        } else {
            intent.putExtra("text", text)
            intent.putExtra("connected", connected)
            startForegroundService(intent)
        }
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        LinkService.onDisconnect = null
        super.cleanUpFlutterEngine(flutterEngine)
    }

    /** Full screen: the status and navigation bars hide, and come back for a while with a swipe. */
    private fun fullscreen(on: Boolean) {
        if (Build.VERSION.SDK_INT >= 30) {
            val c = window.insetsController ?: return
            if (on) {
                c.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                c.hide(WindowInsets.Type.systemBars())
            } else {
                c.show(WindowInsets.Type.systemBars())
            }
        } else {
            @Suppress("DEPRECATION")
            window.decorView.systemUiVisibility = if (on) {
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or View.SYSTEM_UI_FLAG_FULLSCREEN or
                    View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or View.SYSTEM_UI_FLAG_LAYOUT_STABLE or
                    View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
            } else {
                View.SYSTEM_UI_FLAG_VISIBLE
            }
        }
    }

    companion object {
        private const val ASK_NOTIFICATIONS = 1
        private const val ASK_MICROPHONE = 2
        private const val ASK_STORAGE = 3
        private const val OPEN_DOWNLOAD = 3
        private const val PICK_FILES = 4

        /** The intent's extra: ShareActivity kept files for the app (Files.takeShared). */
        const val SHARED = "store.themechanic.portlight.SHARED"
    }
}
