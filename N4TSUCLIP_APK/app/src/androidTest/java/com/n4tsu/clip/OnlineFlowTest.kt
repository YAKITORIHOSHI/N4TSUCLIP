package com.n4tsu.clip

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import com.n4tsu.clip.ui.theme.N4TSUCLIPTheme
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class OnlineFlowTest {
    @get:Rule val compose = createComposeRule()

    @Test fun onlineAccountFormsWorkWithoutLanPermission() {
        val commands = mutableListOf<JSONObject>()
        compose.setContent {
            N4TSUCLIPTheme {
                DevicesPane(
                    snapshot = JSONObject(), busy = false, lanAllowed = false, requestLan = {},
                    pair = {}, sync = {}, update = { _, _, _ -> }, forget = {}, copyAddress = {}, openChat = {},
                ) {
                    OnlinePane(JSONObject().put("configured", true), busy = false) { command, done ->
                        commands.add(command)
                        val reply = when (command.getString("action")) {
                            "register" -> "confirm_email"
                            "recover" -> "reset_email_sent"
                            else -> "notice"
                        }
                        done(Result.success(JSONObject().put("result", reply)))
                    }
                }
            }
        }

        compose.onNodeWithText("Allow local network").assertIsDisplayed()
        compose.onNodeWithText("Online").performClick().assertIsSelected()
        compose.onNodeWithText("Sign in").assertIsNotEnabled()
        compose.onNodeWithText("Create account").performScrollTo().performClick()
        compose.onNodeWithText("Email address").performTextInput("tester@example.test")
        compose.onNodeWithText("Password").performTextInput("account-password")
        compose.onNodeWithContentDescription("Show password").performClick()
        compose.onNodeWithContentDescription("Hide password").assertIsDisplayed()
        compose.onNodeWithText("Password").performImeAction()
        compose.onNodeWithText("Confirm your email").assertIsDisplayed()
        compose.onNodeWithText("Code from your email").performTextInput("123456")
        compose.onNodeWithText("Confirm email").performScrollTo().performClick()

        compose.onNodeWithText("Forgot password?").performScrollTo().performClick()
        compose.onNodeWithText("Send reset code").performScrollTo().performClick()
        compose.onNodeWithText("Set a new password").assertIsDisplayed()
        compose.onNodeWithText("Update password").assertIsNotEnabled()
        compose.onNodeWithText("Code from your email").performTextInput("654 321")
        compose.onNodeWithText("New password").performTextInput("new-password")
        compose.onNodeWithText("Update password").performScrollTo().performClick()
        compose.onNodeWithText("Sign in to Online").assertIsDisplayed()
        compose.runOnIdle {
            assertEquals(listOf("register", "verify", "recover", "reset"), commands.map { it.getString("action") })
            assertEquals("654321", commands.last().getString("code"))
        }
    }
}
