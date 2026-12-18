package com.n4tsu.clip

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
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

private const val PASSWORD_REQUIREMENTS =
    "Use at least 8 characters with an uppercase letter, a lowercase letter, a number, and a symbol."

private fun meetsPasswordRequirements(password: String): Boolean =
    password.codePointCount(0, password.length) >= 8 &&
        password.any { it in 'A'..'Z' } &&
        password.any { it in 'a'..'z' } &&
        password.any { it in '0'..'9' } &&
        password.any { it in '!'..'/' || it in ':'..'@' || it in '['..'`' || it in '{'..'~' }

private enum class AccountForm(val title: String, val action: String, val button: String, val hint: String? = null) {
    Login("Account Login", "login", "Sign in"),
    Register("Create your account", "register", "Create account", "We’ll email you a confirmation code."),
    Verify("Confirm your email", "verify", "Confirm email", "Enter the confirmation code from your email."),
    Recover("Forgot password", "recover", "Send reset code", "We’ll email you a password reset code."),
    Reset("Set a new password", "reset", "Update password", "Use the reset code from your email."),
}

@Composable
private fun PasswordVisibilityButton(name: String, visible: Boolean, enabled: Boolean, toggle: () -> Unit) {
    val action = if (visible) "Hide" else "Show"
    OutlinedButton(
        toggle, Modifier.padding(end = 8.dp).semantics { contentDescription = "$action $name" },
        enabled = enabled, contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
    ) {
        Text(action, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun AccountError(message: String) {
    Text(
        message, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
    )
}

@Composable
private fun OnlineButtonContent(label: String, pending: Boolean) {
    Box(contentAlignment = Alignment.Center) {
        Text(label, Modifier.alpha(if (pending) 0f else 1f))
        if (pending) {
            CircularProgressIndicator(
                modifier = Modifier.size(18.dp).semantics { contentDescription = "$label in progress" },
                color = MaterialTheme.colorScheme.primary,
                strokeWidth = 2.dp,
            )
        }
    }
}

@Composable
internal fun OnlinePane(
    status: JSONObject?,
    busy: Boolean,
    pendingAction: String? = null,
    submit: (JSONObject, (Result<JSONObject>) -> Unit) -> Unit,
) {
    if (status == null) return
    val focus = LocalFocusManager.current
    val account = status.optionalString("account")
    val configured = status.optBoolean("configured")
    var form by remember { mutableStateOf(AccountForm.Login) }
    var email by remember { mutableStateOf("") }
    var password by remember(account) { mutableStateOf("") }
    var code by remember(account) { mutableStateOf("") }
    var invite by remember { mutableStateOf("") }
    var passwordVisible by remember(account) { mutableStateOf(false) }
    var failure by remember { mutableStateOf<String?>(null) }
    var changingPassword by remember(account) { mutableStateOf(false) }
    var confirmation by remember(account) { mutableStateOf("") }
    var confirmationVisible by remember(account) { mutableStateOf(false) }
    var changeCodeSent by remember(account) { mutableStateOf(false) }
    var changeVerified by remember(account) { mutableStateOf(false) }

    fun switch(next: AccountForm) {
        focus.clearFocus()
        form = next
        password = ""
        code = ""
        passwordVisible = false
        confirmation = ""
        confirmationVisible = false
        failure = null
    }

    fun closePasswordChange() {
        changingPassword = false
        changeCodeSent = false
        changeVerified = false
        switch(AccountForm.Login)
    }

    fun run(action: String, vararg values: Pair<String, String>) {
        focus.clearFocus()
        failure = null
        passwordVisible = false
        confirmationVisible = false
        val command = JSONObject().put("action", action)
        for ((name, value) in values) command.put(name, value)
        submit(command) { result ->
            result.onSuccess { reply ->
                when (reply.optString("result")) {
                    "confirm_email" -> switch(AccountForm.Verify)
                    "reset_email_sent" -> switch(AccountForm.Reset)
                    "password_change_code_sent" -> {
                        code = ""
                        changeCodeSent = true
                    }
                    "password_change_verified" -> {
                        code = ""
                        changeVerified = true
                    }
                    "notice" -> {
                        if (action == "change_password") closePasswordChange()
                        else {
                            invite = ""
                            switch(AccountForm.Login)
                        }
                    }
                }
            }.onFailure { error ->
                failure = error.localizedMessage ?: "Could not complete the request. Try again."
            }
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (!configured) {
            Text(status.optionalString("issue") ?: "Online is unavailable in this build.")
        } else if (account != null) {
            val accountEmail = status.optionalString("email")
            Text("Online account", style = MaterialTheme.typography.titleLarge)
            Text("Email address", style = MaterialTheme.typography.labelMedium)
            Text(accountEmail ?: "Email unavailable", style = MaterialTheme.typography.titleMedium)
            if (changingPassword) {
                BackHandler(!busy) { closePasswordChange() }
                HorizontalDivider()
                Text("Change password", style = MaterialTheme.typography.titleMedium)
                if (changeVerified) {
                    val matches = password == confirmation
                    val ready = !busy && matches && meetsPasswordRequirements(password)
                    fun changePassword() {
                        if (ready) run("change_password", "password" to password)
                    }
                    OutlinedTextField(
                        password, { password = it.take(128) }, Modifier.fillMaxWidth(),
                        label = { Text("New password") }, singleLine = true, enabled = !busy,
                        supportingText = { Text(PASSWORD_REQUIREMENTS) },
                        visualTransformation = if (passwordVisible) VisualTransformation.None else PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Next),
                        trailingIcon = {
                            PasswordVisibilityButton("new password", passwordVisible, !busy) {
                                passwordVisible = !passwordVisible
                            }
                        },
                    )
                    val mismatch = confirmation.isNotEmpty() && !matches
                    OutlinedTextField(
                        confirmation, { confirmation = it.take(128) }, Modifier.fillMaxWidth(),
                        label = { Text("Confirm New Password") }, singleLine = true, enabled = !busy,
                        isError = mismatch,
                        supportingText = if (mismatch) ({ Text("The passwords don’t match.") }) else null,
                        visualTransformation = if (confirmationVisible) VisualTransformation.None else PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                        keyboardActions = KeyboardActions(onDone = { changePassword() }),
                        trailingIcon = {
                            PasswordVisibilityButton("password confirmation", confirmationVisible, !busy) {
                                confirmationVisible = !confirmationVisible
                            }
                        },
                    )
                    Button(::changePassword, Modifier.fillMaxWidth(), enabled = ready) {
                        OnlineButtonContent("Update password", pendingAction == "change_password")
                    }
                } else {
                    val ready = !busy && code.length >= 6
                    fun verifyCode() {
                        if (ready) run("verify_password_change_code", "code" to code)
                    }
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedTextField(
                            code, { code = it.filter { digit -> digit in '0'..'9' }.take(10) }, Modifier.weight(1f),
                            label = { Text("Email code") }, singleLine = true, enabled = !busy,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                            keyboardActions = KeyboardActions(onDone = { verifyCode() }),
                        )
                        OutlinedButton(
                            { run("send_password_change_code") },
                            enabled = !busy, contentPadding = PaddingValues(horizontal = 12.dp),
                        ) {
                            OnlineButtonContent(
                                if (changeCodeSent) "Resend code" else "Send code",
                                pendingAction == "send_password_change_code",
                            )
                        }
                    }
                    Button(::verifyCode, Modifier.fillMaxWidth(), enabled = ready) {
                        OnlineButtonContent("Verify code", pendingAction == "verify_password_change_code")
                    }
                }
                OutlinedButton(::closePasswordChange, enabled = !busy) { Text("Cancel") }
            } else {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton({
                        failure = null
                        changingPassword = true
                    }, enabled = accountEmail != null && !busy) {
                        Text("Change password")
                    }
                    OutlinedButton({ run("logout") }, enabled = !busy) {
                        OnlineButtonContent("Sign out", pendingAction == "logout")
                    }
                }
                HorizontalDivider()
                Text("Pair a device", style = MaterialTheme.typography.titleMedium)
                Text("Each person copies their invite and adds the other device’s invite. Share invites privately.")
                OutlinedButton({ run("invite") }, enabled = !busy) {
                    OnlineButtonContent("Copy my invite", pendingAction == "invite")
                }
                OutlinedTextField(
                    invite, { invite = it.take(800) }, Modifier.fillMaxWidth(),
                    label = { Text("Other device’s Online invite") }, singleLine = true, enabled = !busy,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done, autoCorrectEnabled = false),
                    keyboardActions = KeyboardActions(onDone = {
                        if (invite.isNotBlank() && !busy) run("pair", "invite" to invite.trim())
                    }),
                )
                Button({ run("pair", "invite" to invite.trim()) }, Modifier.fillMaxWidth(), enabled = invite.isNotBlank() && !busy) {
                    OnlineButtonContent("Add online device", pendingAction == "pair")
                }
            }
        } else {
            BackHandler(form != AccountForm.Login && !busy) { switch(AccountForm.Login) }
            val needsCode = form == AccountForm.Verify || form == AccountForm.Reset
            val needsNewPassword = form == AccountForm.Register || form == AccountForm.Reset
            val needsPassword = form == AccountForm.Login || needsNewPassword
            val ready = !busy && email.isNotBlank() && (!needsCode || code.length >= 6) &&
                (form != AccountForm.Login || password.isNotEmpty()) &&
                (!needsNewPassword || meetsPasswordRequirements(password))
            fun submitForm() {
                if (!ready) return
                val fields = mutableListOf("email" to email.trim())
                if (needsCode) fields.add("code" to code)
                if (needsPassword) fields.add("password" to password)
                run(form.action, *fields.toTypedArray())
            }

            Text(form.title, style = MaterialTheme.typography.titleLarge)
            form.hint?.let {
                Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium)
            }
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
                    supportingText = if (needsNewPassword) ({ Text(PASSWORD_REQUIREMENTS) }) else null,
                    visualTransformation = if (passwordVisible) VisualTransformation.None else PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { submitForm() }),
                    trailingIcon = {
                        PasswordVisibilityButton("password", passwordVisible, !busy) {
                            passwordVisible = !passwordVisible
                        }
                    },
                )
            }
            if (form == AccountForm.Login) {
                OutlinedButton({ switch(AccountForm.Recover) }, Modifier.align(Alignment.End), enabled = !busy) {
                    Text("Forgot password?")
                }
            }
            failure?.let { AccountError(it) }
            Button(::submitForm, Modifier.fillMaxWidth(), enabled = ready) {
                OnlineButtonContent(form.button, pendingAction == form.action)
            }
            HorizontalDivider()
            if (form == AccountForm.Login) {
                OutlinedButton({ switch(AccountForm.Register) }, Modifier.fillMaxWidth(), enabled = !busy) {
                    Text("Create account")
                }
            } else {
                FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    OutlinedButton({ switch(AccountForm.Login) }, enabled = !busy) { Text("Back to sign in") }
                    when (form) {
                        AccountForm.Verify -> OutlinedButton({ run("resend", "email" to email.trim()) }, enabled = !busy && email.isNotBlank()) {
                            OnlineButtonContent("Resend code", pendingAction == "resend")
                        }
                        AccountForm.Recover -> OutlinedButton({ switch(AccountForm.Reset) }, enabled = !busy) { Text("Enter reset code") }
                        AccountForm.Reset -> OutlinedButton({ switch(AccountForm.Recover) }, enabled = !busy) { Text("Request another code") }
                        AccountForm.Login, AccountForm.Register -> Unit
                    }
                }
            }
        }
        if (configured) {
            status.optionalString("issue")?.let {
                Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall)
            }
        }
        if (account != null) {
            failure?.let { AccountError(it) }
        }
    }
}
