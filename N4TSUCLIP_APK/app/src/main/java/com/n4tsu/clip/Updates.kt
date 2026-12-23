package com.n4tsu.clip

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import android.provider.Settings
import androidx.annotation.RequiresApi
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.File
import androidx.core.net.toUri

internal data class Update(val version: String, val file: File)

/** Downloads a checked release and hands it to Android, which closes the app to install it. */
internal class Updates(private val context: Context) {
    private val folder = File(context.cacheDir, "updates")

    private val searching = Mutex()

    suspend fun find(): Update? = withContext(Dispatchers.IO) {
        searching.withLock {
            val reply = parseReply(Native.update(folder.absolutePath))
            val update = reply.optionalString("path")?.let { Update(reply.getString("version"), File(it)) }
            // Older packages, and the one this version was installed from, are no longer needed.
            folder.listFiles()?.filter { it != update?.file }?.forEach { it.delete() }
            update
        }
    }

    fun allowed() = Build.VERSION.SDK_INT < 26 || context.packageManager.canRequestPackageInstalls()

    @RequiresApi(Build.VERSION_CODES.O)
    fun permission() = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
        "package:${context.packageName}".toUri())

    @SuppressLint("RequestInstallPackagesPolicy")
    suspend fun install(update: Update) = withContext(Dispatchers.IO) {
        status.value = null
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(context.packageName)
            setSize(update.file.length())
            if (Build.VERSION.SDK_INT >= 31) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
        }
        val id = installer.createSession(params)
        try {
            installer.openSession(id).use { session ->
                session.openWrite("n4tsuclip.apk", 0, update.file.length()).use { output ->
                    update.file.inputStream().use { it.copyTo(output) }
                    session.fsync(output)
                }
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                    if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
                val result = PendingIntent.getBroadcast(context, id, Intent(context, UpdateReceiver::class.java), flags)
                session.commit(result.intentSender)
            }
        } catch (failure: Throwable) {
            runCatching { installer.abandonSession(id) }
            throw failure
        }
    }

    companion object {
        /** What Android said about the last installation that did not finish. */
        val status = MutableStateFlow<String?>(null)
    }
}

class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT) ?: return
                context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            PackageInstaller.STATUS_SUCCESS -> File(context.cacheDir, "updates").deleteRecursively()
            PackageInstaller.STATUS_FAILURE_ABORTED -> Unit
            else -> Updates.status.value =
                intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "Android did not install the update"
        }
    }
}
