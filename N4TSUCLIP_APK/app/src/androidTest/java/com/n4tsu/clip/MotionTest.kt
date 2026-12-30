package com.n4tsu.clip

import androidx.compose.foundation.layout.Column
import androidx.compose.material3.Button
import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import com.n4tsu.clip.ui.theme.N4TSUCLIPTheme
import org.junit.Rule
import org.junit.Test

class MotionTest {
    @get:Rule val compose = createComposeRule()

    @Test fun tabsKeepTheirStateAndOnlyTheActivePageRemainsInteractive() {
        var screen by mutableStateOf("Chats")
        compose.setContent {
            N4TSUCLIPTheme {
                Column {
                    MobileTabs(screen) { screen = it }
                    MobileTabContent(screen, null, Modifier.weight(1f)) {
                        var count by rememberSaveable { mutableStateOf(0) }
                        Button({ count++ }) { Text("$screen count $count") }
                    }
                }
            }
        }

        compose.onNodeWithText("Chats count 0").performClick()
        compose.onNodeWithText("Devices").performClick()
        compose.onNodeWithText("Devices").assertIsSelected()
        compose.onNodeWithText("Chats count 1").assertDoesNotExist()
        compose.onNodeWithText("Devices count 0").assertIsDisplayed()
        compose.onNodeWithText("Chats").performClick()
        compose.onNodeWithText("Chats count 1").assertIsDisplayed()
    }
}
