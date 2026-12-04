package store.themechanic.portlight

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.os.Build
import android.os.IBinder

/**
 * While Portlight signs in or is connected, this keeps the app in the foreground for Android, with a
 * notification that says so: Android 15 and 16 cut the network of apps in the background, and the tailnet
 * would stop (phase 0, test 1, 18/11/2026). Tapping the notification brings Portlight back; while connected
 * it also has «Disconnect», which the app does at once (from the background too). It ends with the app's
 * task, and when the app says so.
 */
class LinkService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            // The app ends its connections, then tells the service to stop; without the app, it stops now.
            onDisconnect?.invoke() ?: stopSelf()
            return START_NOT_STICKY
        }
        val text = intent?.getStringExtra("text") ?: "Connected"
        val connected = intent?.getBooleanExtra("connected", false) == true
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Connection", NotificationManager.IMPORTANCE_LOW).apply {
                description = "Shown while Portlight is signing in or connected"
                setShowBadge(false)
            }
        )
        val open = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Portlight")
            .setContentText(text)
            .setOngoing(true)
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_SERVICE)
        if (connected) {
            val disconnect = PendingIntent.getService(
                this, 1,
                Intent(this, LinkService::class.java).setAction(ACTION_DISCONNECT),
                PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(
                Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_notification), "Disconnect", disconnect)
                    .build()
            )
        }
        val notification = builder.build()
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(ID, notification)
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    companion object {
        private const val CHANNEL = "connection"
        private const val ID = 1
        private const val ACTION_DISCONNECT = "store.themechanic.portlight.DISCONNECT"

        /** The app's «disconnect everything», while it is there (set by MainActivity). */
        var onDisconnect: (() -> Unit)? = null
    }
}
