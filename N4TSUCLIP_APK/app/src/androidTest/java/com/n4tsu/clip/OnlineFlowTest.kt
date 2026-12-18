package com.n4tsu.clip

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.getUnclippedBoundsInRoot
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
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class OnlineFlowTest {
    @get:Rule val compose = createComposeRule()

    @Test fun onlineAccountFormsWorkWithoutLanPermission() {
        val commands = mutableListOf<JSONObject>()
        var pendingAction by mutableStateOf<String?>(null)
        var completeResend: ((Result<JSONObject>) -> Unit)? = null
        compose.setContent {
            N4TSUCLIPTheme {
                DevicesPane(
                    snapshot = JSONObject(), busy = pendingAction != null, lanAllowed = false, requestLan = {},
                    pair = {}, sync = {}, update = { _, _, _ -> }, forget = {}, copyAddress = {}, openChat = {},
                ) {
                    OnlinePane(JSONObject().put("configured", true), busy = pendingAction != null, pendingAction = pendingAction) { command, done ->
                        commands.add(command)
                        val action = command.getString("action")
                        if (action == "resend" && commands.count { it.getString("action") == "resend" } == 1) {
                            pendingAction = action
                            completeResend = done
                        } else {
                            val reply = when (action) {
                                "register", "resend" -> "confirm_email"
                                "recover" -> "reset_email_sent"
                                else -> "notice"
                            }
                            done(Result.success(JSONObject().put("result", reply)))
                        }
                    }
                }
            }
        }

        compose.onNodeWithText("Allow local network").assertIsDisplayed()
        compose.onNodeWithText("Online").performClick().assertIsSelected()
        val signIn = compose.onNodeWithText("Sign in").assertIsNotEnabled().getUnclippedBoundsInRoot()
        val passwordHelp = compose.onNodeWithText("Forgot password?").getUnclippedBoundsInRoot()
        val createAccount = compose.onNodeWithText("Create account").getUnclippedBoundsInRoot()
        assertTrue(passwordHelp.bottom <= signIn.top && signIn.bottom <= createAccount.top)
        assertEquals(signIn.left, createAccount.left)
        assertEquals(signIn.right, createAccount.right)
        compose.onNodeWithText("Create account").performScrollTo().performClick()
        compose.onNodeWithText("Enter confirmation code").assertDoesNotExist()
        compose.onNodeWithText("Code from your email").assertDoesNotExist()
        compose.onNodeWithText("Email address").performTextInput("tester@example.test")
        compose.onNodeWithText("Password").performTextInput("account-password")
        compose.onNodeWithText("Create account").assertIsNotEnabled()
        compose.onNodeWithText("Password").performTextInput("A1!")
        compose.onNodeWithContentDescription("Show password").performClick()
        compose.onNodeWithContentDescription("Hide password").assertIsDisplayed()
        compose.onNodeWithText("Password").performImeAction()
        compose.onNodeWithText("Confirm your email").assertIsDisplayed()
        compose.onNodeWithText("Code from your email").performTextInput("000000")
        val resend = compose.onNodeWithText("Resend code").performScrollTo()
        val resendBounds = resend.getUnclippedBoundsInRoot()
        resend.performClick()
        compose.onNodeWithContentDescription("Resend code in progress").assertIsDisplayed()
        compose.onNodeWithContentDescription("Confirm email in progress").assertDoesNotExist()
        compose.onNodeWithText("Resend code").assertIsNotEnabled()
        assertEquals(resendBounds, compose.onNodeWithText("Resend code").getUnclippedBoundsInRoot())
        compose.runOnIdle {
            pendingAction = null
            requireNotNull(completeResend)(Result.failure(IllegalStateException("Try again after 43 seconds.")))
        }
        compose.onNodeWithText("Try again after 43 seconds.").performScrollTo().assertIsDisplayed()
        compose.onNodeWithText("Confirm email").assertIsEnabled()
        compose.onNodeWithText("Resend code").performScrollTo().performClick()
        compose.onNodeWithText("Confirm email").assertIsNotEnabled()
        compose.onNodeWithText("Code from your email").performTextInput("123456")
        compose.onNodeWithText("Confirm email").performScrollTo().performClick()

        compose.onNodeWithText("Forgot password?").performScrollTo().performClick()
        compose.onNodeWithText("Send reset code").performScrollTo().performClick()
        compose.onNodeWithText("Set a new password").assertIsDisplayed()
        compose.onNodeWithText("Update password").assertIsNotEnabled()
        compose.onNodeWithText("Code from your email").performTextInput("654 321")
        compose.onNodeWithText("New password").performTextInput("New-Pass2!")
        compose.onNodeWithText("Update password").performScrollTo().performClick()
        compose.onNodeWithText("Account Login").assertIsDisplayed()
        compose.onNodeWithText("Password").performTextInput("existing-password")
        compose.onNodeWithText("Sign in").performScrollTo().performClick()
        compose.runOnIdle {
            assertEquals(listOf("register", "resend", "resend", "verify", "recover", "reset", "login"), commands.map { it.getString("action") })
            assertEquals("654321", commands[5].getString("code"))
            assertEquals("existing-password", commands.last().getString("password"))
        }
    }

    @Test fun signedInAccountVerifiesCodeBeforeConfirmingNewPassword() {
        val commands = mutableListOf<JSONObject>()
        val account = JSONObject().put("configured", true).put("account", "test-account")
            .put("email", "tester@example.test")
        compose.setContent {
            N4TSUCLIPTheme {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    OnlinePane(account, busy = false) { command, done ->
                        commands.add(command)
                        val reply = when (command.getString("action")) {
                            "send_password_change_code" -> "password_change_code_sent"
                            "verify_password_change_code" -> "password_change_verified"
                            else -> "notice"
                        }
                        done(Result.success(JSONObject().put("result", reply)))
                    }
                }
            }
        }

        compose.onNodeWithText("tester@example.test").assertIsDisplayed()
        compose.onNodeWithText("Change password").performClick()
        val field = compose.onNodeWithText("Email code").getUnclippedBoundsInRoot()
        val sendButton = compose.onNodeWithText("Send code").performScrollTo()
        val send = sendButton.getUnclippedBoundsInRoot()
        assertTrue(field.right < send.left && field.top <= send.top && send.bottom <= field.bottom)
        sendButton.performClick()
        val resend = compose.onNodeWithText("Resend code").performScrollTo().assertIsDisplayed().getUnclippedBoundsInRoot()
        val newField = compose.onNodeWithText("Email code").getUnclippedBoundsInRoot()
        assertTrue(newField.right < resend.left && newField.top <= resend.top && resend.bottom <= newField.bottom)
        compose.onNodeWithText("Verify code").assertIsNotEnabled()
        compose.onNodeWithText("Current password").assertDoesNotExist()
        compose.onNodeWithText("New password").assertDoesNotExist()
        compose.onNodeWithText("Email code").performTextInput("123 456")
        compose.onNodeWithText("Verify code").performScrollTo().performClick()
        compose.onNodeWithText("Email code").assertDoesNotExist()
        compose.onNodeWithText("New password").performTextInput("New-Pass2!")
        compose.onNodeWithContentDescription("Show new password").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Hide new password").assertIsDisplayed()
        compose.onNodeWithContentDescription("Hide new password").performClick()
        compose.onNodeWithText("Confirm New Password").performTextInput("New-Pass2")
        compose.onNodeWithText("The passwords don’t match.").performScrollTo().assertIsDisplayed()
        compose.onNodeWithText("Update password").assertIsNotEnabled()
        compose.onNodeWithText("Confirm New Password").performTextInput("!")
        compose.onNodeWithText("Update password").performScrollTo().performClick()
        compose.onNodeWithText("Change password").performScrollTo().assertIsDisplayed()
        compose.runOnIdle {
            assertEquals(listOf("send_password_change_code", "verify_password_change_code", "change_password"), commands.map { it.getString("action") })
            assertEquals(false, commands.last().has("current_password"))
            assertEquals("New-Pass2!", commands.last().getString("password"))
            assertEquals("123456", commands[1].getString("code"))
        }
    }
}
