package com.n4tsu.clip

import android.content.ClipboardManager
import android.graphics.Color
import android.net.wifi.WifiManager
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.dp
import com.n4tsu.clip.ui.theme.N4TSUCLIPTheme
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import kotlin.concurrent.thread
import kotlin.time.Duration.Companion.milliseconds

internal const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"

class MainActivity : ComponentActivity() {
    private var focused by mutableStateOf(false)
    private var active by mutableStateOf(false)
    private var allowed by mutableStateOf(false)
    private var multicast: WifiManager.MulticastLock? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val bars = SystemBarStyle.dark(Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = bars, navigationBarStyle = bars)
        val files = DeviceFiles(applicationContext)
        val updates = Updates(applicationContext)
        val background = BackgroundSync(applicationContext)
        setContent { N4TSUCLIPTheme { MobileApp(files, updates, background) } }
    }

    override fun onResume() {
        super.onResume()
        refreshPermission()
        active = true
        visible.value = true
        multicast = runCatching {
            applicationContext.getSystemService(WifiManager::class.java)
                .createMulticastLock("N4TSUCLIP").apply { acquire() }
        }.getOrNull()
    }

    override fun onPause() {
        active = false
        visible.value = false
        multicast?.release()
        multicast = null
        super.onPause()
    }

    override fun onStop() {
        super.onStop()
        thread { runCatching { Native.request("""{"op":"rest"}""") } }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        focused = hasFocus
    }

    private fun refreshPermission() {
        allowed = localNetworkAllowed(this)
    }

    companion object {
        /** The background service leaves received copies to this window while it shows. */
        internal val visible = MutableStateFlow(false)
    }

    @Composable
    private fun MobileApp(files: DeviceFiles, updates: Updates, background: BackgroundSync) {
        val scope = rememberCoroutineScope()
        val snackbar = remember { SnackbarHostState() }
        var screen by rememberSaveable { mutableStateOf("Chats") }
        var peer by rememberSaveable { mutableStateOf<String?>(null) }
        var snapshot by remember { mutableStateOf(JSONObject()) }
        var started by remember { mutableStateOf(false) }
        var error by remember { mutableStateOf<String?>(null) }
        var restart by remember { mutableIntStateOf(0) }
        var busy by remember { mutableStateOf(false) }
        var pendingOnlineAction by remember { mutableStateOf<String?>(null) }
        var draft by remember { mutableStateOf<DraftFile?>(null) }
        var revision by remember { mutableIntStateOf(0) }
        var lastClip by remember { mutableStateOf<Long?>(null) }
        var exportRow by rememberSaveable { mutableStateOf<Long?>(null) }
        var answering by remember { mutableStateOf<String?>(null) }
        var update by remember { mutableStateOf<Update?>(null) }
        val installIssue by Updates.status.collectAsState()
        val sync = snapshot.optBoolean("sync")
        val canRead = active && focused && started
        val chatPeer = peer.takeIf { screen == "Chats" }
        val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { refreshPermission() }
        // The service also runs without this permission. Android then hides its notification.
        val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
        var receiveClosed by remember { mutableStateOf(background.enabled) }
        val syncing = sync || snapshot.optLong("paused_until") > 0

        LaunchedEffect(started, active, snapshot.has("sync"), syncing, receiveClosed) {
            if (started && active && snapshot.has("sync")) background.update(syncing)
        }

        fun askToNotify() {
            if (receiveClosed && SyncService.needsPermission(this)) {
                notifications.launch(android.Manifest.permission.POST_NOTIFICATIONS)
            }
        }

        fun notice(message: String) {
            scope.launch { snackbar.showSnackbar(message, withDismissAction = true) }
        }

        suspend fun handle(work: suspend () -> Unit) {
            try {
                work()
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                notice(failure.localizedMessage ?: "Action failed")
            }
        }

        fun runAction(onlineAction: String? = null, work: suspend () -> Unit) {
            if (busy) return
            busy = true
            pendingOnlineAction = onlineAction
            scope.launch {
                try {
                    handle(work)
                } finally {
                    pendingOnlineAction = null
                    busy = false
                }
            }
        }

        fun setDraft(next: DraftFile?) {
            draft?.file?.delete()
            draft = next
        }

        fun openChat(id: String) {
            if (peer != id) setDraft(null)
            peer = id
            screen = "Chats"
        }

        val attach = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) runAction { setDraft(files.stage(uri)) }
        }
        val export = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
            val row = exportRow
            exportRow = null
            if (uri != null && row != null) runAction {
                files.export(row, uri)
                notice("Attachment downloaded")
            }
        }

        LaunchedEffect(allowed, restart) {
            started = false
            error = null
            try {
                files.start(allowed)
                started = true
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                error = failure.localizedMessage ?: "Could not open N4TSUCLIP"
            } catch (_: LinkageError) {
                error = "This installation is missing the native library for your device"
            }
        }

        fun install(ready: Update) {
            if (!updates.allowed()) {
                notice("Allow N4TSUCLIP to install updates, then select Update again.")
                startActivity(updates.permission())
            } else runAction { updates.install(ready) }
        }

        LaunchedEffect(installIssue) {
            installIssue?.let { notice("Update not installed · $it") }
        }

        // Android can pause the app for hours. Reconnect at once instead of waiting for old timers.
        LaunchedEffect(started, active) {
            if (started && active) runCatching { call("reconnect") }
        }

        val autoUpdate = snapshot.optBoolean("auto_update", false)
        LaunchedEffect(started, active, autoUpdate) {
            if (!started || !active || !autoUpdate) return@LaunchedEffect
            while (isActive && update == null) {
                delay(4_000.milliseconds)
                // Without a connection, the next opening tries again.
                try {
                    update = updates.find()
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (_: Exception) {
                }
                delay((6 * 60 * 60 * 1000L).milliseconds)
            }
        }

        LaunchedEffect(allowed, started, active, chatPeer, screen) {
            if (!started || !active) return@LaunchedEffect
            while (isActive) {
                try {
                    val next = call("poll", "peer" to chatPeer, "history" to (screen == "Clipboard"), "focused" to focused)
                    snapshot = next
                    error = null
                    next.optionalString("notice")?.let(::notice)
                    next.optJSONObject("apply")?.let { clip ->
                        val row = clip.getLong("row")
                        if (focused && active) {
                            handle {
                                if (files.copyItem(row, clip.getBoolean("image"), clip.optionalString("file")) { focused && active }) {
                                    call("applied", "row" to row)
                                }
                            }
                        }
                    }
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (failure: Exception) {
                    error = failure.localizedMessage ?: "Could not read the session"
                }
                delay(650.milliseconds)
            }
        }

        DisposableEffect(files, active) {
            val listener = ClipboardManager.OnPrimaryClipChangedListener { revision++ }
            if (active) files.clipboard.addPrimaryClipChangedListener(listener)
            onDispose { if (active) files.clipboard.removePrimaryClipChangedListener(listener) }
        }

        LaunchedEffect(canRead, revision, sync, chatPeer) {
            if (!canRead) return@LaunchedEffect
            delay(120.milliseconds)
            handle {
                val current = files.revision(revision)
                val previous = lastClip
                lastClip = current
                if (previous == null || previous == current || (!sync && chatPeer == null)) return@handle
                val clip = files.readClipboard(imagesOnly = !sync) ?: return@handle
                val image = clip.image
                if (image == null) {
                    if (sync) files.share(clip)
                } else {
                    val file = files.stage(image, files.clipboardImageName(image))
                    var kept = false
                    try {
                        if (chatPeer != null && draft == null && !busy) {
                            val preview = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { draftThumbnail(file.file) }
                            if (preview != null && draft == null && !busy) {
                                setDraft(file)
                                kept = true
                            }
                        }
                        if (sync) call("clip", "path" to file.file.absolutePath)
                    } finally {
                        if (!kept) file.file.delete()
                    }
                }
            }
        }

        BackHandler(chatPeer != null) {
            peer = null
            setDraft(null)
        }

        val devices = snapshot.entries("devices")
        val selected = devices.find { it.getString("id") == chatPeer }
        Scaffold(snackbarHost = { SnackbarHost(snackbar) }) { insets ->
            Column(
                Modifier.fillMaxSize().padding(insets).consumeWindowInsets(insets).imePadding().padding(horizontal = 16.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                    Image(painterResource(R.drawable.n4tsuclip), null, Modifier.size(34.dp))
                    Text("N4TSUCLIP", style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
                }
                MobileTabs(screen) { screen = it }
                update?.let { ready ->
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("Version ${ready.version} is ready", Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                        Button({ install(ready) }, enabled = !busy) { Text("Update") }
                    }
                }
                if (!started || error != null) {
                    Text(error ?: "Opening encrypted storage…")
                    if (!started && error != null) OutlinedButton({ restart++ }) { Text("Retry") }
                } else MobileTabContent(screen, selected?.getString("id"), Modifier.weight(1f)) {
                    when (screen) {
                        "Chats" -> if (selected == null) {
                            ChatList(devices, openDevices = { screen = "Devices" }, openChat = ::openChat)
                        } else {
                            val messages = if (snapshot.optionalString("peer") == chatPeer) snapshot.entries("messages") else emptyList()
                            ChatPane(selected, messages, snapshot.reactions(), draft, busy, canRead,
                                back = { peer = null; setDraft(null) },
                                attach = { attach.launch(arrayOf("*/*")) },
                                remove = { setDraft(null) },
                                submit = { text, done -> runAction {
                                    val file = draft?.let { JSONObject().put("path", it.file.absolutePath).put("name", it.name) }
                                    call("send", "peer" to chatPeer, "text" to text, "attachment" to file)
                                    setDraft(null)
                                    done()
                                } },
                                download = { row, name -> exportRow = row; export.launch(name) },
                                copy = { row -> runAction {
                                    if (files.copyItem(row, false) { focused && active }) notice("Copied")
                                } },
                                seen = { rows -> handle { call("seen", "rows" to rows) } },
                                react = { row, emoji -> runAction { call("react", "row" to row, "emoji" to emoji) } },
                                cancel = { row -> runAction { call("cancel", "row" to row) } },
                                unsend = { row, forAll -> runAction { call("unsend", "row" to row, "for_all" to forAll) } },
                                retry = { runAction { call("retry") } },
                            )
                        }
                        "Clipboard" -> ClipboardPane(devices, snapshot.entries("clips"), snapshot.optJSONObject("last_copy")) { row, image ->
                            runAction {
                                if (files.copyItem(row, image) { focused && active }) notice("Copied")
                            }
                        }
                        "Devices" -> DevicesPane(snapshot, busy, allowed, { permission.launch(LOCAL_NETWORK) },
                            pair = { address -> runAction { call("pair", "address" to address) } },
                            sync = { enabled -> runAction {
                                lastClip = files.revision(revision)
                                call("sync", "enabled" to enabled)
                                if (enabled) askToNotify()
                            } },
                            pause = { minutes -> runAction { call("pause", "seconds" to minutes * 60) } },
                            background = receiveClosed,
                            receiveInBackground = { enabled ->
                                background.enabled = enabled
                                receiveClosed = enabled
                                if (sync) askToNotify()
                            },
                            clips = { id, text, images, included -> runAction {
                                call("peer_clips", "peer" to id, "text" to text, "images" to images, "files" to included)
                            } },
                            update = { id, send, apply -> runAction { call("peer_sync", "peer" to id, "send" to send, "apply" to apply) } },
                            forget = { id -> runAction { call("forget", "peer" to id) } },
                            copyAddress = { address -> files.copyAddress(address); notice("Address copied") },
                            openChat = ::openChat,
                            loadReceivedMediaSources = { loaded -> runAction {
                                val sources = call("received_media_sources").entries("sources")
                                if (sources.isEmpty()) notice("No received files or images are saved on this device.")
                                else loaded(sources)
                            } },
                            deleteReceivedMedia = { id -> runAction {
                                call("delete_received_media", "peer" to id)
                                notice("Received files and images deleted")
                            } },
                            autoUpdate = { enabled -> runAction { call("auto_update", "enabled" to enabled) } },
                            checkForUpdate = { runAction {
                                update = updates.find()
                                if (update == null) notice("You have the latest version")
                            } },
                            online = {
                                OnlinePane(snapshot.optJSONObject("account"), busy, pendingOnlineAction) { command, done ->
                                    runAction(command.getString("action")) {
                                        val result = try {
                                            val reply = call("online", "command" to command)
                                            when (reply.optString("result")) {
                                                "invite" -> {
                                                    files.copyInvite(reply.getString("value"))
                                                    notice("Online invite copied. Share it privately.")
                                                }
                                                "notice" -> notice(reply.getString("value"))
                                                "confirm_email" -> notice("Check your email for the confirmation code.")
                                                "reset_email_sent" -> notice("A reset code was requested for that email.")
                                                "password_change_code_sent" -> notice("Check your email for the password change code.")
                                            }
                                            Result.success(reply)
                                        } catch (cancelled: CancellationException) {
                                            throw cancelled
                                        } catch (failure: Exception) {
                                            Result.failure(failure)
                                        }
                                        done(result)
                                    }
                                }
                            },
                        )
                    }
                }
            }
        }

        val request = snapshot.entries("requests").firstOrNull { it.getString("id") != answering && !it.optBoolean("confirmed") }
        if (allowed && request != null) {
            val id = request.getString("id")
            fun answer(accept: Boolean) {
                answering = id
                scope.launch {
                    handle { call("confirm", "id" to id, "accepted" to accept) }
                    delay(900.milliseconds)
                    answering = null
                }
            }
            AlertDialog(
                onDismissRequest = {},
                title = { Text("Pair with ${request.getString("name")}") },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text(request.getString("address"))
                        Text("Compare this code on both devices.")
                        Text(request.getString("code"), style = MaterialTheme.typography.headlineSmall)
                    }
                },
                dismissButton = { OutlinedButton({ answer(false) }) { Text("Reject") } },
                confirmButton = { Button({ answer(true) }) { Text("Codes match") } },
            )
        }
    }
}
