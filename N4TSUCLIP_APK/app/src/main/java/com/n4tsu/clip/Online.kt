package com.n4tsu.clip

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import org.json.JSONObject

private enum class AccountForm(val title: String, val action: String, val button: String, val hint: String? = null) {
    Login("Sign in to Online", "login", "Sign in"),
    Register("Create your account", "register", "Create account", "You’ll get a confirmation code by email."),
    Verify("Confirm your email", "verify", "Confirm email", "Use the code sent to your email address."),
    Recover("Forgot password", "recover", "Send reset code", "Enter the email address for your account."),
    Reset("Set a new password", "reset", "Update password", "Use your email code to set a new password."),
}

@Composable
internal fun OnlinePane(status: JSONObject?, busy: Boolean, submit: (JSONObject, (Result<JSONObject>) -> Unit) -> Unit) {
    val focus = LocalFocusManager.current
    var form by remember { mutableStateOf(AccountForm.Login) }
    var email by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var invite by remember { mutableStateOf("") }
    var passwordVisible by remember { mutableStateOf(false) }
    var failure by remember { mutableStateOf<String?>(null) }

    fun switch(next: AccountForm) {
        focus.clearFocus()
        form = next
        password = ""
        code = ""
        passwordVisible = false
        failure = null
    }

    fun run(action: String, vararg values: Pair<String, String>) {
        focus.clearFocus()
        failure = null
        passwordVisible = false
        val command = JSONObject().put("action", action)
        for ((name, value) in values) command.put(name, value)
        submit(command) { result ->
            result.onSuccess { reply ->
                when (reply.optString("result")) {
                    "confirm_email" -> switch(AccountForm.Verify)
                    "reset_email_sent" -> switch(AccountForm.Reset)
                    "notice" -> {
                        invite = ""
                        switch(AccountForm.Login)
                    }
                }
            }.onFailure { error ->
                failure = error.localizedMessage ?: "Could not complete the request. Try again."
            }
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        if (status == null) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        } else if (!status.optBoolean("configured")) {
            Text(status.optionalString("issue") ?: "This build needs a Supabase project to use Online.")
        } else if (status.optionalString("account") != null) {
            Text(status.optionalString("email") ?: "Signed in", style = MaterialTheme.typography.titleMedium)
            Text("Each person copies their invite and adds the other device’s invite. Share invites privately.")
            OutlinedButton({ run("invite") }, enabled = !busy) { Text("Copy my invite") }
            OutlinedTextField(
                invite, { invite = it.take(800) }, Modifier.fillMaxWidth(),
                label = { Text("Other device’s Online invite") }, singleLine = true, enabled = !busy,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done, autoCorrectEnabled = false),
                keyboardActions = KeyboardActions(onDone = {
                    if (invite.isNotBlank() && !busy) run("pair", "invite" to invite.trim())
                }),
            )
            Button({ run("pair", "invite" to invite.trim()) }, Modifier.fillMaxWidth(), enabled = invite.isNotBlank() && !busy) {
                Text("Add online device")
            }
            TextButton({ run("logout") }, enabled = !busy) { Text("Sign out") }
        } else {
            BackHandler(form != AccountForm.Login && !busy) { switch(AccountForm.Login) }
            val needsCode = form == AccountForm.Verify || form == AccountForm.Reset
            val needsPassword = form == AccountForm.Login || form == AccountForm.Register || form == AccountForm.Reset
            val ready = !busy && email.isNotBlank() && (!needsCode || code.length >= 6) && (!needsPassword || password.isNotEmpty())
            fun submitForm() {
                if (!ready) return
                val fields = mutableListOf("email" to email.trim())
                if (needsCode) fields.add("code" to code)
                if (needsPassword) fields.add("password" to password)
                run(form.action, *fields.toTypedArray())
            }

            Text(form.title, style = MaterialTheme.typography.titleLarge)
            form.hint?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
            OutlinedTextField(
                email, { email = it.take(254) }, Modifier.fillMaxWidth(),
                label = { Text("Email address") }, singleLine = true, enabled = !busy,
                keyboardOptions = KeyboardOptions(
                    keyboardType = KeyboardType.Email,
                    imeAction = if (needsCode || needsPassword) ImeAction.Next else ImeAction.Done,
                ),
                keyboardActions = KeyboardActions(onDone = { submitForm() }),
            )
            if (needsCode) {
                OutlinedTextField(
                    code, { code = it.filter { digit -> digit in '0'..'9' }.take(10) }, Modifier.fillMaxWidth(),
                    label = { Text("Code from your email") }, singleLine = true, enabled = !busy,
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Number,
                        imeAction = if (needsPassword) ImeAction.Next else ImeAction.Done,
                    ),
                    keyboardActions = KeyboardActions(onDone = { submitForm() }),
                )
            }
            if (needsPassword) {
                OutlinedTextField(
                    password, { password = it.take(128) }, Modifier.fillMaxWidth(),
                    label = { Text(if (form == AccountForm.Reset) "New password" else "Password") },
                    singleLine = true, enabled = !busy,
                    visualTransformation = if (passwordVisible) VisualTransformation.None else PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { submitForm() }),
                    trailingIcon = {
                        val visibilityLabel = if (passwordVisible) "Hide password" else "Show password"
                        TextButton(
                            { passwordVisible = !passwordVisible },
                            Modifier.semantics { contentDescription = visibilityLabel }, enabled = !busy,
                        ) {
                            Text(if (passwordVisible) "Hide" else "Show", style = MaterialTheme.typography.labelMedium)
                        }
                    },
                )
            }
            Button(::submitForm, Modifier.fillMaxWidth(), enabled = ready) { Text(form.button) }
            if (form == AccountForm.Login) {
                OutlinedButton({ switch(AccountForm.Register) }, Modifier.fillMaxWidth(), enabled = !busy) { Text("Create account") }
                TextButton({ switch(AccountForm.Recover) }, enabled = !busy) { Text("Forgot password?") }
            } else {
                when (form) {
                    AccountForm.Register -> TextButton({ switch(AccountForm.Verify) }, enabled = !busy) { Text("Enter confirmation code") }
                    AccountForm.Verify -> TextButton({ run("resend", "email" to email.trim()) }, enabled = !busy && email.isNotBlank()) { Text("Resend code") }
                    AccountForm.Recover -> TextButton({ switch(AccountForm.Reset) }, enabled = !busy) { Text("Enter reset code") }
                    AccountForm.Reset -> TextButton({ switch(AccountForm.Recover) }, enabled = !busy) { Text("Request another code") }
                    AccountForm.Login -> Unit
                }
                TextButton({ switch(AccountForm.Login) }, enabled = !busy) { Text("Back to sign in") }
            }
        }
        status?.takeIf { it.optBoolean("configured") }?.optionalString("issue")?.let {
            Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall)
        }
        failure?.let {
            Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Polite }, color = MaterialTheme.colorScheme.error)
        }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
    }
}
