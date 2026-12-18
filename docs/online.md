# Set up Online connections

## Supabase project

1. Open **SQL Editor** in the project's Supabase dashboard. Run any migrations your project is missing in this order. Run each migration once.

   1. [Online connections](../supabase/migrations/20261218052800_n4tsuclip_online.sql)
   2. [File relay and private Storage bucket](../supabase/migrations/20261218111834_n4tsuclip_file_storage.sql)
   3. [Encrypted message removal inbox](../supabase/migrations/20261218120924_n4tsuclip_message_removals.sql)

2. Under **Authentication → Sign In / Providers → Email**, allow signups and enable **Confirm email**. Under **Authentication → Email Templates**, save the code-based **Confirm sign up** and **Reset password** bodies. [Copy the N4TSUCLIP templates](auth-email-templates.md)
3. Configure **Authentication → SMTP Settings** for delivery outside your Supabase project team. Free projects created on or after June 3, 2026 also need custom SMTP or a Send Email hook to edit templates on the Free plan. [Template eligibility](https://supabase.com/docs/guides/auth/auth-email-templates#hosted-projects) · [Supabase SMTP setup](https://supabase.com/docs/guides/auth/auth-smtp)
4. To enforce the app's password rules through Supabase Auth as well, return to **Authentication → Sign In / Providers → Email**, set **Minimum password length** to **8**, and set **Password requirements** to require an uppercase letter, a lowercase letter, a number, and a symbol. [Supabase password security](https://supabase.com/docs/guides/auth/password-security)
5. In the same Email provider settings, set **Email OTP expiration** to **300 seconds** and save. Supabase applies this five-minute limit to email codes and email links across the project. [Supabase email OTP expiration](https://supabase.com/docs/guides/auth/auth-email-passwordless#with-otp)

## Build or run with the project

The native build reads the project URL and publishable key from `supabase/.env.local` under `NEXT_PUBLIC_SUPABASE_URL` and `NEXT_PUBLIC_SUPABASE_PUBLISHABLE_KEY`. Build environments can instead set `N4TSUCLIP_SUPABASE_URL` and `N4TSUCLIP_SUPABASE_PUBLISHABLE_KEY` before building Rust or Android. Desktop launches can override those two values at runtime. The `.env.local` file is ignored by Git.

The GitHub **Release builds** workflow reads those two `N4TSUCLIP_` settings from repository variables.

## Sign in and connect

1. On desktop, select the person icon above Quit to open **Account Login**. You can also open **Pair device → Online** or **Settings → Online account**. On Android, open **Devices → Online**. Choose **Create account** to register or **Sign in** with a confirmed account. Use **Forgot password?** to request a reset code and choose a new password.
2. On both devices, select **Copy my invite**. Share each invite with the other device owner over a channel you already trust. Each person pastes the other's invite and selects **Add online device**. Each invite pins an installation's key.
3. Open the paired device's conversation and send a message. **Sent** means the encrypted relay accepted it. **Delivered** means the other device saved it and returned an authenticated receipt. Choose **LAN** when pairing a device you can reach directly. On Android, the LAN option requests local network permission.

## Send and manage files

Online transfers support images and any attachment type up to 64 MiB per file. When both devices support the Storage relay, it holds encrypted files until the paired recipient's app is running and signed in. The recipient automatically downloads the file into local conversation history. Once it saves the file, the app deletes the cloud parts and confirms delivery. Older paired builds can still transfer over the previous Online relay.

Open the conversation to preview supported files or save an attachment to a location you choose. To remove a device's received files and images from local history, select **Delete received files and images** under **Settings → Local history** on desktop or **Devices → Local history** on Android. Files you have exported are kept separately.

## Remove a message

Open the message's **⋮** menu on desktop or **More** on Android. **Unsent for me** removes the message and its attachments from your conversation. **Unsent for all** is available for messages you sent and queues their removal on the paired device as well. To stop a queued send, use **Cancel queued parts** on desktop or **Cancel transfer** on Android.

Pending removals survive app restarts in the encrypted local profile. LAN removals resume when both updated apps can reach each other. Online removals pass through an encrypted inbox. Once an instruction reaches the inbox, the receiver can apply it while the sender is offline. Instructions have no scheduled expiry and clear after the receiver saves the removal and the sender verifies its acknowledgment.

## Manage your account

Open the person icon on desktop or **Devices → Online** on Android to see the signed-in email address. Select **Change password**, request a code, and paste it into the code field. After verifying the code, enter and confirm the new password. Supabase sends the code using the **Reset password** template. If you're signed out, use **Forgot password?** from the sign-in screen.

New passwords require at least eight characters with an uppercase letter, a lowercase letter, a number, and a symbol. You can still sign in with your existing password.

## If a confirmation email is missing

Wait for any resend cooldown to finish, then select **Resend code** once. If the message appears in Gmail's Spam folder, open it and select **Report not spam**. Use the code from the latest email. In **Authentication → Users**, check whether the account is already confirmed. Confirmed accounts can sign in or use **Forgot password?**. [Gmail spam controls](https://support.google.com/mail/answer/1366858)

For an unconfirmed account, verify that custom SMTP is enabled and saved, and that **Confirm sign up** renders `{{ .Token }}`. With Gmail, use `smtp.gmail.com` on port **465**, the sending Gmail address as the username, and its Google app password. Check **Logs Explorer → Auth** at the time of the resend for a delivery error. [Gmail SMTP settings](https://support.google.com/a/answer/176600) · [Supabase Auth logs](https://supabase.com/docs/guides/telemetry/logs)

Online inbox polling runs while the app is running. The cloud receives routing metadata and encrypted payloads. Both devices keep local conversation history in their encrypted profiles. Sign out to stop Online activity for the current account.
