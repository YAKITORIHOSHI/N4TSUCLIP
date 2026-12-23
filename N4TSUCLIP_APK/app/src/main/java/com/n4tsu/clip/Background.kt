package com.n4tsu.clip

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import androidx.core.content.edit
import kotlin.time.Duration.Companion.milliseconds

internal fun localNetworkAllowed(context: Context) = Build.VERSION.SDK_INT < 37 ||
    context.checkSelfPermission(LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED

/** Lets received copies arrive while the app is closed. Off until the user turns it on. */
internal class BackgroundSync(private val context: Context) {
    private val prefs = context.getSharedPreferences("background", Context.MODE_PRIVATE)

    var enabled: Boolean
        get() = prefs.getBoolean("enabled", false)
        set(value) {
            prefs.edit { putBoolean("enabled", value) }
            // While this is off, Android does not even wake the app after a restart.
            context.packageManager.setComponentEnabledSetting(
                ComponentName(context, StartReceiver::class.java),
                if (value) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DEFAULT,
                PackageManager.DONT_KILL_APP,
            )
            if (!value) stop()
        }

    /** Remembers the sync setting for a restart, when the encrypted profile is still closed. */
    fun update(syncing: Boolean) {
        prefs.edit { putBoolean("syncing", syncing) }
        if (enabled && syncing) start() else stop()
    }

    fun startAfterRestart() {
        if (enabled && prefs.getBoolean("syncing", false)) start()
    }

    private fun stop() {
        context.stopService(Intent(context, SyncService::class.java))
    }

    private fun start() {
        // Android refuses this in some restricted states. Opening the app starts it later.
        runCatching { ContextCompat.startForegroundService(context, Intent(context, SyncService::class.java)) }
    }
}

/**
 * Keeps devices connected and puts received copies on the clipboard while the app is closed.
 * Android lets an app in the background write the clipboard but not read it, so sending needs a tap.
 */
class SyncService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private var work: Job? = null
    private var shown: String? = null

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        running = true
        if (shown == null) show("Receiving copies", paused = false)
        if (!BackgroundSync(this).enabled) {
            stopSelf()
            return START_NOT_STICKY
        }
        val action = intent?.action
        if (action != null) scope.launch {
            attempt {
                DeviceFiles(applicationContext).start(localNetworkAllowed(this@SyncService))
                when (action) {
                    PAUSE -> call("pause", "seconds" to 60 * 60)
                    RESUME -> call("sync", "enabled" to true)
                }
            }
        }
        if (work == null) work = scope.launch { receive() }
        return START_STICKY
    }

    private suspend fun receive() {
        val files = DeviceFiles(applicationContext)
        var seen = 0L
        while (scope.isActive) {
            // The open app applies copies itself.
            MainActivity.visible.first { !it }
            var wait = 30L
            attempt {
                files.start(localNetworkAllowed(this))
                val state = call("background")
                val paused = state.getLong("paused_until") > 0
                if (!state.getBoolean("sync") && !paused) {
                    stopSelf()
                    return
                }
                val sources = state.optJSONArray("sources") ?: JSONArray()
                show(
                    when {
                        paused -> "Paused for up to an hour"
                        sources.length() == 0 -> "Turn on Apply received copies for a device"
                        else -> "Receiving copies from " + List(sources.length()) { sources.getString(it) }.joinToString()
                    },
                    paused,
                )
                state.optJSONObject("apply")?.let { clip ->
                    val row = clip.getLong("row")
                    if (files.copyItem(row, clip.getBoolean("image"), clip.optionalString("file")) { true }) {
                        call("applied", "row" to row)
                    }
                }
                wait = 5 * 60L
                if (paused) wait = (state.getLong("paused_until") - System.currentTimeMillis() / 1000).coerceIn(1, wait)
            }
            // Sleeps until a copy arrives, instead of waking the processor to ask for one.
            seen = withContext(Dispatchers.IO) { Native.await(seen, wait) }
        }
    }

    private inline fun attempt(work: () -> Unit) {
        try {
            work()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            // The next round tries again. The app shows lasting problems when it opens.
        }
    }

    private fun show(text: String, paused: Boolean) {
        if (shown == text) return
        val manager = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= 26) manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Background sync", NotificationManager.IMPORTANCE_LOW).apply {
                setShowBadge(false)
            },
        )
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val send = PendingIntent.getActivity(this, 1, SendActivity.intent(this), PendingIntent.FLAG_IMMUTABLE)
        val change = PendingIntent.getService(
            this, 2, Intent(this, SyncService::class.java).setAction(if (paused) RESUME else PAUSE),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notification: Notification = NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_clip)
            .setContentTitle(if (paused) "Clipboard sync is paused" else "Clipboard sync is on")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .addAction(0, getString(R.string.send_clipboard), send)
            .addAction(0, if (paused) "Resume" else "Pause for 1 hour", change)
            .build()
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else {
            startForeground(1, notification)
        }
        shown = text
    }

    override fun onDestroy() {
        running = false
        scope.cancel()
        super.onDestroy()
    }

    companion object {
        private const val CHANNEL = "sync"
        private const val PAUSE = "com.n4tsu.clip.PAUSE"
        private const val RESUME = "com.n4tsu.clip.RESUME"

        @Volatile
        var running = false
            private set

        fun needsPermission(context: Context) = Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    }
}

/** An invisible window. Android only shows the clipboard to the app in front, so this takes a moment there. */
class SendActivity : ComponentActivity() {
    private var sending = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || sending) return
        sending = true
        lifecycleScope.launch {
            val message = try {
                send()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                failure.localizedMessage ?: "Could not send the clipboard"
            }
            Toast.makeText(applicationContext, message, Toast.LENGTH_SHORT).show()
            finish()
        }
    }

    private suspend fun send(): String {
        val files = DeviceFiles(applicationContext)
        val clip = files.readClipboard(imagesOnly = false) ?: return "Copy text, an image, or a file first"
        files.start(localNetworkAllowed(this))
        val reply = files.share(clip)
        val devices = reply.getInt("devices")
        if (!reply.getBoolean("sync")) return "Turn on clipboard sync in N4TSUCLIP first"
        if (devices == 0) return "Turn on Send my copies for a device first"
        // Without the service, Android may stop the app as soon as this window closes.
        if (!SyncService.running) {
            val until = SystemClock.elapsedRealtime() + 5_000
            while (call("background").getLong("queued") > 0 && SystemClock.elapsedRealtime() < until) delay(
                300.milliseconds
            )
        }
        return if (devices == 1) "Sent to 1 device" else "Sent to $devices devices"
    }

    companion object {
        fun intent(context: Context): Intent =
            Intent(context, SendActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}

/** An active tile from Android 12 on: the app is loaded when the tile is added or tapped, not each time it is shown. */
class SendTile : TileService() {
    /** Android remembers this state, so it can show the tile after a restart without loading the app. */
    override fun onTileAdded() {
        qsTile?.apply {
            state = Tile.STATE_INACTIVE
            updateTile()
        }
    }

    override fun onClick() {
        val intent = SendActivity.intent(this)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 3, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(intent)
        }
    }
}

class StartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            BackgroundSync(context).startAfterRestart()
        }
    }
}
