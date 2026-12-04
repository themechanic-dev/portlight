package store.themechanic.portlight

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Share → Portlight (M12): another app (Gallery, Files…) gives files. They are opened here at once (the right to
 * read them is this activity's), kept, and the app comes to the front to ask which computer they go to. Its own
 * small activity, not the app's: the app stays one, in its own task, whoever shares.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uris = Files.urisOf(intent)
        if (uris.isEmpty()) {
            finish()
            return
        }
        val app = applicationContext
        Thread {
            val items = Files.open(app, uris)
            runOnUiThread {
                if (items.isNotEmpty()) {
                    Files.keepShared(items)
                    startActivity(
                        Intent(app, MainActivity::class.java)
                            .putExtra(MainActivity.SHARED, true)
                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
                    )
                }
                finish()
            }
        }.start()
    }
}
