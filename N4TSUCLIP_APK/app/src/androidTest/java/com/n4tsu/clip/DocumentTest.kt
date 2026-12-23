package com.n4tsu.clip

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.performScrollTo
import com.n4tsu.clip.ui.theme.N4TSUCLIPTheme
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class DocumentTest {
    @get:Rule val compose = createComposeRule()

    private fun text(type: String, value: String, level: Int = 0, marker: String? = null) = JSONObject()
        .put("type", type).put("level", level).put("indent", if (marker == null) 0 else 1).put("quote", 0)
        .put("marker", marker ?: JSONObject.NULL)
        .put("spans", JSONArray().put(JSONObject().put("text", value).put("bold", false).put("link", JSONObject.NULL)))

    @Test fun longDocumentsOpenShortAndGrow() {
        val blocks = listOf(
            text("heading", "Release plan", 1),
            text("p", "Fix the reconnect", marker = "☑"),
            JSONObject().put("type", "table").put("rows", JSONArray("""[["Device","State"],["Laptop","ready"]]""")),
            JSONObject().put("type", "code").put("text", "cargo test"),
        ) + List(12) { text("p", "Paragraph $it ".repeat(12).trim()) } + text("p", "The last line")
        assertTrue(excerpt(blocks) in 4 until blocks.size)
        assertEquals(2, excerpt(blocks.take(2)))
        compose.setContent {
            N4TSUCLIPTheme {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    DocumentBody(1, JSONObject().put("blocks", JSONArray(blocks)).put("cut", false))
                }
            }
        }
        compose.onNodeWithText("Release plan").assertIsDisplayed()
        compose.onNodeWithText("Laptop").assertIsDisplayed()
        compose.onNodeWithText("cargo test").assertIsDisplayed()
        compose.onNodeWithText("The last line").assertDoesNotExist()
        compose.onNodeWithText("Show more").performScrollTo().performClick()
        compose.onNodeWithText("The last line").performScrollTo().assertIsDisplayed()
        compose.onNodeWithText("Show less").performScrollTo().assertIsDisplayed()
    }
}
