package com.n4tsu.clip

import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import com.n4tsu.clip.ui.theme.N4TSUCLIPTheme
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class ChatListTest {
    @get:Rule val compose = createComposeRule()

    @Test fun unreadIndicatorFollowsConversationState() {
        var unread by mutableStateOf(true)
        compose.setContent {
            N4TSUCLIPTheme {
                val device = JSONObject().put("id", "peer").put("name", "Paired device")
                    .put("preview", "Reacted 😆 to your message").put("unread", unread)
                ChatList(listOf(device), openDevices = {}, openChat = {})
            }
        }
        compose.onNodeWithText("Reacted 😆 to your message").assertIsDisplayed()
        compose.onNodeWithContentDescription("Unread activity").assertIsDisplayed()
        compose.runOnIdle { unread = false }
        compose.onNodeWithContentDescription("Unread activity").assertDoesNotExist()
    }

    @Test fun onlyOutgoingMessagesOfferRemovalForAll() {
        var outgoing by mutableStateOf(true)
        val actions = mutableListOf<Pair<Long, Boolean>>()
        val device = JSONObject().put("id", "peer").put("name", "Paired device").put("online", true)
        compose.setContent {
            N4TSUCLIPTheme {
                Column {
                    val message = JSONObject().put("row", 1L).put("outgoing", outgoing)
                        .put("file", false).put("text", "Message to remove").put("seen", false)
                        .put("state", if (outgoing) "Delivered" else "Saved").put("at", 0)
                    ChatPane(device, listOf(message), emptyList(), draft = null, busy = false, focused = false,
                        back = {}, attach = {}, remove = {}, submit = { _, _ -> }, download = { _, _ -> },
                        copy = {}, seen = {}, react = { _, _ -> }, cancel = {},
                        unsend = { row, forAll -> actions.add(row to forAll) }, retry = {},
                    )
                }
            }
        }
        compose.onNodeWithText("More").performClick()
        compose.onNodeWithText("Unsent for all").performClick()
        compose.runOnIdle {
            assertEquals(listOf(1L to true), actions)
            outgoing = false
        }
        compose.onNodeWithText("More").performClick()
        compose.onNodeWithText("Unsent for all").assertDoesNotExist()
        compose.onNodeWithText("Unsent for me").performClick()
        compose.runOnIdle { assertEquals(listOf(1L to true, 1L to false), actions) }
    }
}
