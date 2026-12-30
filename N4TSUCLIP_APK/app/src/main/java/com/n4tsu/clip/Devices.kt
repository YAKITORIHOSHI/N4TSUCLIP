package com.n4tsu.clip

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.json.JSONObject

@Composable
internal fun ClipboardPane(
    devices: List<JSONObject>,
    clips: List<JSONObject>,
    lastCopy: JSONObject? = null,
    copy: (Long, Boolean) -> Unit,
) {
    val sources = buildMap {
        put("all", "All sources")
        put("local", "This device")
        for (device in devices) put(device.getString("id"), device.getString("name"))
        for (entry in clips.filter { it.getString("direction") == "incoming" }) {
            entry.optionalString("owner")?.let { putIfAbsent(it, entry.getString("device")) }
        }
    }
    var source by rememberSaveable { mutableStateOf("all") }
    var choose by remember { mutableStateOf(false) }
    val filtered = clips.filter {
        when (it.getString("direction")) {
            "local" -> source == "local" || source == "all"
            "incoming" -> source == "all" || source == it.optionalString("owner")
            else -> false
        }
    }
    lastCopy?.let { last ->
        Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), tonalElevation = 2.dp) {
            Column(Modifier.padding(10.dp)) {
                Text("Last copy", style = MaterialTheme.typography.titleMedium)
                Text(last.getString("text"), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
                for (device in last.entries("devices")) {
                    val state = if (device.getBoolean("applied")) "on its clipboard"
                        else if (device.getBoolean("delivered")) "received" else "waiting"
                    Text("${device.getString("name")} · $state", style = MaterialTheme.typography.bodySmall)
                }
            }
        }
    }
    Text("Clipboard history", style = MaterialTheme.typography.headlineSmall)
    Box {
        OutlinedButton({ choose = true }) { Text(sources[source] ?: "All sources", maxLines = 1, overflow = TextOverflow.Ellipsis) }
        DropdownMenu(choose, { choose = false }) {
            for ((id, name) in sources) {
                OutlinedButton({ source = id; choose = false }, Modifier.padding(horizontal = 8.dp)) { Text(name) }
            }
        }
    }
    if (filtered.isEmpty()) Text("No clipboard items from this source.")
    val state = rememberLazyListState()
    LazyColumn(Modifier.scrollFades(state), state = state, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        items(filtered, key = { it.getLong("row") }) { item ->
            val row = item.getLong("row")
            val image = item.getBoolean("image")
            Surface(Modifier.animateItem(), shape = RoundedCornerShape(14.dp), color = MaterialTheme.colorScheme.surfaceVariant) {
                Row(Modifier.fillMaxWidth().padding(10.dp), horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(item.getString("text"), maxLines = 3, overflow = TextOverflow.Ellipsis)
                        val device = if (item.getString("direction") == "local") "This device" else item.getString("device")
                        Text("$device · ${timestamp(item.getLong("at"))}", style = MaterialTheme.typography.bodySmall)
                    }
                    OutlinedButton({ copy(row, image) }) { Text("Copy") }
                }
            }
        }
    }
}

@Composable
internal fun DevicesPane(
    snapshot: JSONObject,
    busy: Boolean,
    lanAllowed: Boolean,
    requestLan: () -> Unit,
    pair: (String) -> Unit,
    sync: (Boolean) -> Unit,
    update: (String, Boolean, Boolean) -> Unit,
    forget: (String) -> Unit,
    copyAddress: (String) -> Unit,
    openChat: (String) -> Unit,
    loadReceivedMediaSources: (((List<JSONObject>) -> Unit) -> Unit)? = null,
    deleteReceivedMedia: (String) -> Unit = {},
    autoUpdate: ((Boolean) -> Unit)? = null,
    checkForUpdate: () -> Unit = {},
    pause: (Int) -> Unit = {},
    background: Boolean = false,
    receiveInBackground: ((Boolean) -> Unit)? = null,
    clips: (String, Boolean, Boolean, Boolean) -> Unit = { _, _, _, _ -> },
    online: @Composable () -> Unit,
) {
    val focus = LocalFocusManager.current
    var address by rememberSaveable { mutableStateOf("") }
    var useOnline by rememberSaveable { mutableStateOf(false) }
    var confirmForget by remember { mutableStateOf<JSONObject?>(null) }
    var mediaSources by remember { mutableStateOf<List<JSONObject>?>(null) }
    var mediaSource by remember { mutableStateOf<JSONObject?>(null) }
    var chooseMediaSource by remember { mutableStateOf(false) }
    val enabled = snapshot.optBoolean("sync")
    val endpoints = snapshot.optJSONArray("endpoints")
    val devices = snapshot.entries("devices")

    fun connect() {
        if (busy || address.isBlank()) return
        focus.clearFocus()
        pair(address.trim())
    }

    val state = rememberLazyListState()
    LazyColumn(
        modifier = Modifier.fillMaxWidth().scrollFades(state),
        state = state,
        contentPadding = PaddingValues(bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("Connect a device", style = MaterialTheme.typography.headlineSmall)
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                    listOf("LAN", "Online").forEachIndexed { index, label ->
                        val onlineRoute = index == 1
                        SegmentedButton(
                            selected = useOnline == onlineRoute,
                            onClick = {
                                focus.clearFocus()
                                useOnline = onlineRoute
                            },
                            shape = SegmentedButtonDefaults.itemShape(index, 2),
                            enabled = !busy,
                            label = { Text(label) },
                        )
                    }
                }
                Text(
                    if (useOnline) "Pair with a device on another network." else "Pair on the same local network or VPN.",
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
        item {
            Surface(Modifier.fillMaxWidth().animateContentSize(), shape = RoundedCornerShape(16.dp), tonalElevation = 2.dp) {
                Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (useOnline) {
                        online()
                    } else if (lanAllowed) {
                        OutlinedTextField(
                            address, { address = it }, Modifier.fillMaxWidth(),
                            label = { Text("IP address or hostname") }, singleLine = true, enabled = !busy,
                            keyboardOptions = KeyboardOptions(
                                keyboardType = KeyboardType.Uri, imeAction = ImeAction.Done, autoCorrectEnabled = false,
                            ),
                            keyboardActions = KeyboardActions(onDone = { connect() }),
                        )
                        Button(::connect, Modifier.fillMaxWidth(), enabled = address.isNotBlank() && !busy) {
                            Text("Connect over LAN")
                        }
                    } else {
                        Text("Grant local network access to pair or send over LAN.")
                        OutlinedButton(requestLan) { Text("Allow local network") }
                    }
                }
            }
        }
        if (!useOnline && lanAllowed) item { Text("This device’s addresses", style = MaterialTheme.typography.titleMedium) }
        items(if (!useOnline && lanAllowed) endpoints?.length() ?: 0 else 0) { index ->
            val endpoint = endpoints!!.getString(index)
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(endpoint, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                OutlinedButton({ copyAddress(endpoint) }) { Text("Copy address") }
            }
        }
        item {
            Text("Clipboard sync", style = MaterialTheme.typography.titleMedium)
            val pausedUntil = snapshot.optLong("paused_until")
            if (pausedUntil > 0) {
                val minutes = maxOf(1, (pausedUntil - System.currentTimeMillis() / 1000 + 59) / 60)
                Text("Paused for $minutes more min", style = MaterialTheme.typography.bodySmall)
            }
            Text(
                if (background) "Android shows new copies only to the app in front. With N4TSUCLIP closed, select Send clipboard in its notification or in Quick Settings."
                else "New copies sync while N4TSUCLIP is open. Send clipboard in Quick Settings also works from other apps.",
                style = MaterialTheme.typography.bodySmall,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton({ sync(!enabled) }, enabled = !busy) { Text(if (enabled) "Pause sync" else "Enable sync") }
                if (enabled) {
                    OutlinedButton({ pause(15) }, enabled = !busy) { Text("15 min") }
                    OutlinedButton({ pause(60) }, enabled = !busy) { Text("1 hour") }
                }
            }
            if (receiveInBackground != null) {
                Row(
                    Modifier.fillMaxWidth().toggleable(background, enabled = !busy, role = Role.Switch, onValueChange = receiveInBackground),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("Background sync", style = MaterialTheme.typography.titleSmall)
                        Text(
                            "Receive copies while N4TSUCLIP is closed. Uses more battery and shows a permanent notification.",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    Switch(background, onCheckedChange = null, enabled = !busy)
                }
            }
        }
        if (loadReceivedMediaSources != null) item {
            Text("Local history", style = MaterialTheme.typography.titleMedium)
            OutlinedButton({
                loadReceivedMediaSources { sources ->
                    mediaSource = sources.singleOrNull()
                    chooseMediaSource = false
                    mediaSources = sources
                }
            }, enabled = !busy) { Text("Delete received files and images") }
        }
        if (autoUpdate != null) item {
            val automatic = snapshot.optBoolean("auto_update", true)
            Text("Updates", style = MaterialTheme.typography.titleMedium)
            Text("N4TSUCLIP ${LocalContext.current.let { it.packageManager.getPackageInfo(it.packageName, 0).versionName }}", style = MaterialTheme.typography.bodySmall)
            OutlinedButton({ autoUpdate(!automatic) }, enabled = !busy) {
                Text("Download new versions · ${if (automatic) "On" else "Off"}")
            }
            OutlinedButton(checkForUpdate, enabled = !busy) { Text("Check for updates") }
        }
        item { Text("Paired devices", style = MaterialTheme.typography.titleMedium) }
        if (devices.isEmpty()) item { Text("Paired devices will appear here.", style = MaterialTheme.typography.bodyMedium) }
        items(devices, key = { it.getString("id") }) { device ->
            val id = device.getString("id")
            val send = device.getBoolean("send")
            val apply = device.getBoolean("apply")
            Surface(Modifier.animateItem(), shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceVariant) {
                Column(Modifier.fillMaxWidth().padding(12.dp)) {
                    Text(device.getString("name"), style = MaterialTheme.typography.titleMedium)
                    val status = if (device.optBoolean("cloud_route")) "Online relay"
                        else if (device.getBoolean("online")) "LAN" else "LAN offline"
                    Text("${device.getString("platform")} · $status", style = MaterialTheme.typography.bodySmall)
                    TextButton({ openChat(id) }) { Text("Open chat") }
                    OutlinedButton({ update(id, !send, apply) }, enabled = !busy) { Text("Send my copies · ${if (send) "On" else "Off"}") }
                    OutlinedButton({ update(id, send, !apply) }, enabled = !busy) { Text("Apply received copies · ${if (apply) "On" else "Off"}") }
                    if (send || apply) {
                        val text = device.optBoolean("text", true)
                        val images = device.optBoolean("images", true)
                        val files = device.optBoolean("files", true)
                        Text("Copies include", style = MaterialTheme.typography.bodySmall)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(text, { clips(id, !text, images, files) }, { Text("Text") }, enabled = !busy)
                            FilterChip(images, { clips(id, text, !images, files) }, { Text("Images") }, enabled = !busy)
                            FilterChip(files, { clips(id, text, images, !files) }, { Text("Files") }, enabled = !busy)
                        }
                    }
                    OutlinedButton({ confirmForget = device }, enabled = !busy) { Text("Forget device") }
                }
            }
        }
    }
    confirmForget?.let { device ->
        AlertDialog(
            onDismissRequest = { confirmForget = null },
            title = { Text("Forget ${device.getString("name")}?" ) },
            text = { Text("You’ll need to pair again before sending. Pending transfers for this device will be cancelled.") },
            confirmButton = { Button({ confirmForget = null; forget(device.getString("id")) }) { Text("Forget device") } },
            dismissButton = { OutlinedButton({ confirmForget = null }) { Text("Keep device") } },
        )
    }
    mediaSources?.let { sources ->
        AlertDialog(
            onDismissRequest = { mediaSources = null },
            title = { Text("Delete received files and images?") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Permanently delete N4TSUCLIP’s local copies of attachments and clipboard images sent by the selected device.")
                    Box {
                        OutlinedButton({ chooseMediaSource = true }) {
                            Text(mediaSource?.getString("name") ?: "Choose a sending device")
                        }
                        DropdownMenu(chooseMediaSource, { chooseMediaSource = false }) {
                            for (source in sources) {
                                TextButton({
                                    mediaSource = source
                                    chooseMediaSource = false
                                }) { Text(source.getString("name")) }
                            }
                        }
                    }
                }
            },
            confirmButton = {
                Button({
                    mediaSource?.let { deleteReceivedMedia(it.getString("id")) }
                    mediaSources = null
                }, enabled = !busy && mediaSource != null) { Text("Delete files and images") }
            },
            dismissButton = { OutlinedButton({ mediaSources = null }) { Text("Cancel") } },
        )
    }
}
