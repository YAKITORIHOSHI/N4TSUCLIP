package com.n4tsu.clip

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException
import org.json.JSONObject

/** A bubble opens with about a screen of text and grows on request. */
private const val EXCERPT = 900

internal fun isMarkdown(name: String) =
    name.endsWith(".md", ignoreCase = true) || name.endsWith(".markdown", ignoreCase = true)

/** Shows a Markdown file as a formatted document with the file itself below it. */
@Composable
internal fun DocumentMessage(row: Long, name: String, size: Long, enabled: Boolean, save: () -> Unit) {
    val document by produceState<Result<JSONObject>?>(null, row) {
        value = try {
            Result.success(call("document", "row" to row))
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            Result.failure(failure)
        }
    }
    document?.fold(
        onSuccess = { DocumentBody(row, it) },
        onFailure = { Text(it.localizedMessage ?: "This document could not be opened", style = MaterialTheme.typography.bodySmall) },
    ) ?: Text("Opening…", style = MaterialTheme.typography.bodySmall)
    HorizontalDivider()
    OutlinedButton(save, enabled = enabled) {
        Text("$name · ${fileSize(size)}", maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
internal fun DocumentBody(row: Long, document: JSONObject) {
    val blocks = remember(document) { document.entries("blocks") }
    val short = remember(blocks) { excerpt(blocks) }
    var expanded by rememberSaveable(row) { mutableStateOf(false) }
    if (blocks.isEmpty()) Text("This document is empty.", style = MaterialTheme.typography.bodySmall)
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        for (block in if (expanded) blocks else blocks.take(short)) Block(block)
    }
    if (short < blocks.size) {
        TextButton({ expanded = !expanded }) { Text(if (expanded) "Show less" else "Show more") }
    }
    if (document.optBoolean("cut") && (expanded || short == blocks.size)) {
        Text("This is the first part. Save the file to read the rest.", style = MaterialTheme.typography.bodySmall)
    }
}

/** Counts the blocks to open with, without ending on a heading or hiding only a line or two. */
internal fun excerpt(blocks: List<JSONObject>): Int {
    var length = 0
    var count = 0
    for (block in blocks) {
        length += when (block.getString("type")) {
            "code" -> block.getString("text").length
            "table" -> block.getJSONArray("rows").toString().length
            else -> block.entries("spans").sumOf { it.getString("text").length }
        } + 40
        if (length > EXCERPT && count > 0) break
        count++
    }
    if (blocks.size - count <= 2) return blocks.size
    while (count > 1 && blocks[count - 1].getString("type") == "heading") count--
    return count
}

@Composable
private fun Block(block: JSONObject) {
    when (block.getString("type")) {
        "rule" -> HorizontalDivider()
        "code" -> Surface(shape = RoundedCornerShape(8.dp), color = MaterialTheme.colorScheme.surface) {
            Text(
                block.getString("text"),
                Modifier.horizontalScroll(rememberScrollState()).padding(8.dp),
                fontFamily = FontFamily.Monospace, softWrap = false, style = MaterialTheme.typography.bodySmall,
            )
        }
        "table" -> Table(block)
        "heading" -> Text(
            spans(block),
            style = when (block.getInt("level")) {
                1 -> MaterialTheme.typography.titleLarge
                2 -> MaterialTheme.typography.titleMedium
                else -> MaterialTheme.typography.titleSmall
            },
        )
        else -> {
            val quote = block.optInt("quote") > 0
            val color = LocalContentColor.current.let { if (quote) it.copy(alpha = 0.72f) else it }
            Row(Modifier.padding(start = (12 * (block.optInt("indent") - 1).coerceAtLeast(0) + if (quote) 10 else 0).dp)) {
                block.optionalString("marker")?.let { Text(it, Modifier.width(24.dp), color = color) }
                Text(spans(block), color = color)
            }
        }
    }
}

@Composable
private fun Table(block: JSONObject) {
    val rows = block.getJSONArray("rows").let { rows ->
        List(rows.length()) { index -> rows.getJSONArray(index).let { cells -> List(cells.length(), cells::getString) } }
    }
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        for (column in 0 until (rows.maxOfOrNull { it.size } ?: 0)) {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                rows.forEachIndexed { index, row ->
                    Text(
                        row.getOrElse(column) { "" }, maxLines = 1,
                        fontWeight = if (index == 0) FontWeight.Bold else null,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
        }
    }
}

@Composable
private fun spans(block: JSONObject): AnnotatedString {
    val link = SpanStyle(color = MaterialTheme.colorScheme.primary, textDecoration = TextDecoration.Underline)
    return remember(block, link) {
        buildAnnotatedString {
            for (span in block.entries("spans")) {
                val style = SpanStyle(
                    fontWeight = if (span.optBoolean("bold")) FontWeight.Bold else null,
                    fontStyle = if (span.optBoolean("italic")) FontStyle.Italic else null,
                    fontFamily = if (span.optBoolean("code")) FontFamily.Monospace else null,
                    textDecoration = if (span.optBoolean("strike")) TextDecoration.LineThrough else null,
                )
                val url = span.optionalString("link")
                if (url == null) withStyle(style) { append(span.getString("text")) }
                else withLink(LinkAnnotation.Url(url, TextLinkStyles(link))) {
                    withStyle(style) { append(span.getString("text")) }
                }
            }
        }
    }
}

internal fun fileSize(bytes: Long): String = when {
    bytes < 1024 -> "$bytes B"
    bytes < 1024 * 1024 -> "${bytes / 1024} KiB"
    else -> "%.1f MiB".format(bytes / (1024.0 * 1024.0))
}
