package com.n4tsu.clip

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.text.format.DateUtils
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

@Composable
internal fun ChatList(devices: List<JSONObject>, openDevices: () -> Unit, openChat: (String) -> Unit) {
    Text("Conversations", style = MaterialTheme.typography.headlineSmall)
    if (devices.isEmpty()) {
        Text("Pair a device to start a conversation.")
        Button(openDevices) { Text("Pair a device") }
    }
    val state = rememberLazyListState()
    LazyColumn(Modifier.scrollFades(state), state = state, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        items(devices, key = { it.getString("id") }) { device ->
            OutlinedButton({ openChat(device.getString("id")) }, Modifier.animateItem().fillMaxWidth(), shape = RoundedCornerShape(16.dp)) {
                Column(Modifier.weight(1f).padding(vertical = 4.dp)) {
                    Text(device.getString("name"), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(device.optionalString("preview") ?: "No messages", maxLines = 1, overflow = TextOverflow.Ellipsis)
                    device.optionalString("status")?.let { Text(it, style = MaterialTheme.typography.labelSmall) }
                }
                if (device.optBoolean("unread")) {
                    Spacer(Modifier.width(8.dp))
                    Surface(
                        Modifier.size(8.dp).semantics { contentDescription = "Unread activity" },
                        shape = CircleShape, color = MaterialTheme.colorScheme.primary,
                    ) {}
                }
            }
        }
    }
}

@Composable
internal fun ChatPane(
    device: JSONObject,
    messages: List<JSONObject>,
    reactions: List<Pair<String, String>>,
    draft: DraftFile?,
    busy: Boolean,
    focused: Boolean,
    back: () -> Unit,
    attach: () -> Unit,
    remove: () -> Unit,
    submit: (String, () -> Unit) -> Unit,
    download: (Long, String) -> Unit,
    copy: (Long) -> Unit,
    seen: suspend (JSONArray) -> Unit,
    react: (Long, String) -> Unit,
    cancel: (Long) -> Unit,
    unsend: (Long, Boolean) -> Unit,
    retry: () -> Unit,
) {
    var input by rememberSaveable(device.getString("id")) { mutableStateOf("") }
    val state = rememberLazyListState()
    val latestMessages by rememberUpdatedState(messages)
    val seenCall by rememberUpdatedState(seen)
    val atlas = rememberReactionAtlas()
    LaunchedEffect(state, focused) {
        if (focused) snapshotFlow {
            val visible = state.layoutInfo.visibleItemsInfo.map { it.key }.toSet()
            latestMessages.filter { it.getLong("row") in visible && !it.getBoolean("outgoing") && !it.getBoolean("seen") }
                .map { it.getLong("row") }
        }.collect { rows -> if (rows.isNotEmpty()) seenCall(JSONArray(rows)) }
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        OutlinedButton(back) { Text("Back") }
        Column(Modifier.weight(1f)) {
            Text(device.getString("name"), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                if (device.optBoolean("cloud_route")) "Online relay"
                else if (device.getBoolean("online")) "LAN" else "LAN offline",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        if (messages.any { it.getString("state") in listOf("Queued", "Sent") }) {
            OutlinedButton(retry, enabled = !busy) { Text("Retry") }
        }
    }
    Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val displayed = messages.asReversed()
        LazyColumn(
            Modifier.weight(1f).fillMaxWidth().scrollFades(state, reverse = true), state = state, reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(8.dp), contentPadding = PaddingValues(vertical = 4.dp),
        ) {
            items(displayed, key = { it.getLong("row") }) { message ->
                Message(message, reactions, atlas, busy, device.optBoolean("cloud_route"), download, copy, react, cancel, unsend,
                    modifier = Modifier.animateItem(),
                )
            }
        }
        Surface(shape = RoundedCornerShape(20.dp), color = MaterialTheme.colorScheme.surfaceVariant) {
            Column(Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                if (draft != null) {
                    val preview by produceState<Bitmap?>(null, draft.file) {
                        value = withContext(Dispatchers.IO) { draftThumbnail(draft.file) }
                    }
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                        preview?.let { Image(it.asImageBitmap(), "Attachment preview", Modifier.size(54.dp)) }
                        Text(draft.name, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        OutlinedButton(remove, enabled = !busy) { Text("Remove") }
                    }
                }
                OutlinedTextField(
                    input, { input = it }, Modifier.fillMaxWidth(),
                    label = { Text("Message") }, maxLines = 4, enabled = !busy,
                    shape = RoundedCornerShape(14.dp),
                )
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    OutlinedButton(attach, enabled = !busy) { Text("Attach file") }
                    Button({ submit(input) { input = "" } }, enabled = !busy && (input.isNotBlank() || draft != null)) { Text("Send") }
                }
            }
        }
    }
}

@Composable
private fun Message(
    message: JSONObject,
    reactions: List<Pair<String, String>>,
    atlas: List<ImageBitmap>,
    busy: Boolean,
    cloud: Boolean,
    download: (Long, String) -> Unit,
    copy: (Long) -> Unit,
    react: (Long, String) -> Unit,
    cancel: (Long) -> Unit,
    unsend: (Long, Boolean) -> Unit,
    modifier: Modifier,
) {
    val row = message.getLong("row")
    val outgoing = message.getBoolean("outgoing")
    val attachment = message.getBoolean("file")
    val text = message.getString("text")
    val state = message.getString("state")
    val pending = state == "Queued" || state == "Sent"
    val mine = message.optionalString("mine")
    val theirs = message.optionalString("theirs")
    var picker by remember { mutableStateOf(false) }
    var actions by remember { mutableStateOf(false) }
    Column(modifier.fillMaxWidth(), horizontalAlignment = if (outgoing) Alignment.End else Alignment.Start) {
        Surface(
            Modifier.widthIn(max = 430.dp), shape = RoundedCornerShape(16.dp),
            color = if (outgoing) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceVariant,
        ) {
            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (attachment && isMarkdown(text)) {
                    DocumentMessage(row, text, message.optLong("size"), enabled = !busy && !pending) { download(row, text) }
                } else if (attachment) {
                    val preview = storedThumbnail(row)
                    if (preview != null) Image(preview, text, Modifier.heightIn(max = 210.dp))
                    else Text(text, style = MaterialTheme.typography.titleSmall)
                } else {
                    Text(text)
                }
                val indicators = listOfNotNull(state.takeIf { outgoing }, timestamp(message.getLong("at")))
                Text(indicators.joinToString(" · "), style = MaterialTheme.typography.labelSmall)
                message.optionalString("error")?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                    if (pending) {
                        if (!cloud || state == "Queued") {
                            OutlinedButton({ cancel(row) }, enabled = !busy) { Text("Cancel transfer") }
                        }
                    } else {
                        if (attachment && isMarkdown(text)) Unit
                        else if (attachment) OutlinedButton({ download(row, text) }, enabled = !busy) { Text("Download") }
                        else OutlinedButton({ copy(row) }, enabled = !busy) { Text("Copy") }
                        if (state in listOf("Saved", "Delivered", "Seen")) {
                            OutlinedButton({ picker = true }, enabled = !busy) { Text("React") }
                        }
                    }
                    Box {
                        TextButton({ actions = true }, enabled = !busy) { Text("More") }
                        DropdownMenu(expanded = actions, onDismissRequest = { actions = false }) {
                            DropdownMenuItem(
                                text = { Text("Unsent for me") },
                                onClick = { actions = false; unsend(row, false) },
                                enabled = !busy,
                            )
                            if (outgoing) {
                                DropdownMenuItem(
                                    text = { Text("Unsent for all") },
                                    onClick = { actions = false; unsend(row, true) },
                                    enabled = !busy,
                                )
                            }
                        }
                    }
                }
                if (mine != null || theirs != null) {
                    Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                        if (theirs != null) ReactionImage(theirs, "Their reaction", reactions, atlas)
                        if (mine != null) ReactionImage(mine, "Your reaction", reactions, atlas)
                    }
                }
            }
        }
    }
    if (picker) {
        var more by remember { mutableStateOf(false) }
        AlertDialog(
            onDismissRequest = { picker = false },
            title = { Text("Choose a reaction") },
            text = {
                LazyColumn(Modifier.heightIn(max = 320.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    items(reactions.take(if (more) reactions.size else 6).chunked(4)) { group ->
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            group.forEach { (emoji, label) ->
                                OutlinedButton({ picker = false; react(row, emoji) }, Modifier.size(49.dp), contentPadding = PaddingValues(0.dp)) {
                                    ReactionImage(emoji, if (emoji == mine) "Remove $label reaction" else label, reactions, atlas)
                                }
                            }
                        }
                    }
                    if (!more) item { OutlinedButton({ more = true }) { Text("+ More") } }
                }
            },
            confirmButton = { OutlinedButton({ picker = false }) { Text("Close") } },
        )
    }
}

@Composable
internal fun storedThumbnail(row: Long): ImageBitmap? {
    val bitmap by produceState<ImageBitmap?>(null, row) {
        value = withContext(Dispatchers.IO) {
            val bytes = Native.thumbnail(row)
            if (bytes.isEmpty()) null else BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
        }
    }
    return bitmap
}

@Composable
private fun rememberReactionAtlas(): List<ImageBitmap> {
    val resources = LocalResources.current
    return remember(resources) {
        val bitmap = BitmapFactory.decodeResource(resources, R.drawable.reactions, BitmapFactory.Options().apply { inScaled = false })
        val columns = intArrayOf(150, 396, 645, 891, 1136, 1383)
        val rows = intArrayOf(164, 409, 644, 883)
        rows.flatMap { y -> columns.map { x -> Bitmap.createBitmap(bitmap, x - 115, y - 115, 230, 230).asImageBitmap() } }
    }
}

@Composable
private fun ReactionImage(emoji: String, label: String, reactions: List<Pair<String, String>>, atlas: List<ImageBitmap>) {
    atlas.getOrNull(reactions.indexOfFirst { it.first == emoji })?.let { Image(it, label, Modifier.size(27.dp)) }
}

internal fun timestamp(at: Long): String = DateUtils.getRelativeTimeSpanString(at * 1000).toString()
