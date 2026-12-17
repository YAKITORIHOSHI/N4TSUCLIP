package com.n4tsu.clip

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.json.JSONObject

@Composable
internal fun ClipboardPane(devices: List<JSONObject>, clips: List<JSONObject>, copy: (Long, Boolean) -> Unit) {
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
    LazyColumn(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        items(filtered, key = { it.getLong("row") }) { item ->
            val row = item.getLong("row")
            val image = item.getBoolean("image")
            Surface(shape = RoundedCornerShape(14.dp), color = MaterialTheme.colorScheme.surfaceVariant) {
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
    pair: (String) -> Unit,
    sync: (Boolean) -> Unit,
    update: (String, Boolean, Boolean) -> Unit,
    forget: (String) -> Unit,
    copyAddress: (String) -> Unit,
) {
    var address by rememberSaveable { mutableStateOf("") }
    var confirmForget by remember { mutableStateOf<JSONObject?>(null) }
    val enabled = snapshot.optBoolean("sync")
    val endpoints = snapshot.optJSONArray("endpoints")
    LazyColumn(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        item {
            Text("Pair a device", style = MaterialTheme.typography.headlineSmall)
            OutlinedTextField(
                address, { address = it }, Modifier.fillMaxWidth(),
                label = { Text("IP address or hostname") }, singleLine = true,
            )
            Button({ pair(address.trim()) }, enabled = address.isNotBlank() && !busy) { Text("Connect") }
        }
        item { Text("This device’s addresses", style = MaterialTheme.typography.titleMedium) }
        items(endpoints?.length() ?: 0) { index ->
            val endpoint = endpoints!!.getString(index)
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(endpoint, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                OutlinedButton({ copyAddress(endpoint) }) { Text("Copy address") }
            }
        }
        item {
            Text("Clipboard sync", style = MaterialTheme.typography.titleMedium)
            Text("New copies sync while N4TSUCLIP has focus.", style = MaterialTheme.typography.bodySmall)
            OutlinedButton({ sync(!enabled) }, enabled = !busy) { Text(if (enabled) "Pause sync" else "Enable sync") }
        }
        item { Text("Paired devices", style = MaterialTheme.typography.titleMedium) }
        items(snapshot.entries("devices"), key = { it.getString("id") }) { device ->
            val id = device.getString("id")
            val send = device.getBoolean("send")
            val apply = device.getBoolean("apply")
            Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceVariant) {
                Column(Modifier.fillMaxWidth().padding(12.dp)) {
                    Text(device.getString("name"), style = MaterialTheme.typography.titleMedium)
                    val status = if (device.getBoolean("online")) "Online" else "Offline"
                    Text("${device.getString("platform")} · $status", style = MaterialTheme.typography.bodySmall)
                    OutlinedButton({ update(id, !send, apply) }, enabled = !busy) { Text("Send my copies · ${if (send) "On" else "Off"}") }
                    OutlinedButton({ update(id, send, !apply) }, enabled = !busy) { Text("Apply received copies · ${if (apply) "On" else "Off"}") }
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
}
