# Set up Online connections

## Supabase project

1. Open **SQL Editor** in the project's Supabase dashboard and run the [N4TSUCLIP Online migration](../supabase/migrations/20261218052800_n4tsuclip_online.sql) once. It creates the link and encrypted relay tables, participant-only row-level security policies, and an hourly cleanup job for relay rows over seven days old.
2. Under **Authentication → Sign In / Providers → Email**, allow signups and keep email confirmation enabled. Under **Authentication → Email Templates**, add the code below to both **Confirm sign up** and **Reset password**. Use code-only templates for a dedicated N4TSUCLIP project. The app verifies the code in its own form. [Supabase email templates](https://supabase.com/docs/guides/auth/auth-email-templates)

   ```html
   <p>Enter this code in N4TSUCLIP.</p>
   <p><strong>{{ .Token }}</strong></p>
   ```

3. For email delivery to people outside the Supabase project team, configure **Authentication → SMTP Settings** with your email provider. [Supabase SMTP setup](https://supabase.com/docs/guides/auth/auth-smtp)

## Build or run with the project

The native build reads the project URL and publishable key from `supabase/.env.local` under `NEXT_PUBLIC_SUPABASE_URL` and `NEXT_PUBLIC_SUPABASE_PUBLISHABLE_KEY`. Build environments can instead set `N4TSUCLIP_SUPABASE_URL` and `N4TSUCLIP_SUPABASE_PUBLISHABLE_KEY` before building Rust or Android. Desktop launches can override those two values at runtime. The `.env.local` file is ignored by Git.

The GitHub **Release builds** workflow reads those two `N4TSUCLIP_` settings from repository variables.

## Sign in and connect

1. On desktop, open **Pair device → Online** or **Settings → Online account**. On Android, open **Devices → Online**. Choose **Create account** to register or **Sign in** with a confirmed account. Use **Forgot password?** to request a reset code and choose a new password.
2. On both devices, select **Copy my invite**. Share each invite with the other device owner over a channel you already trust. Each person pastes the other's invite and selects **Add online device**. Each invite pins an installation's key.
3. Open the paired device's conversation and send a message. **Sent** means the encrypted relay accepted it. **Delivered** means the other device saved it and returned an authenticated receipt. Choose **LAN** when pairing a device you can reach directly. On Android, the LAN option requests local network permission.

Online inbox polling runs while the app is running. The cloud receives routing metadata and encrypted payloads. Both devices keep local conversation history in their encrypted profiles. Sign out to stop Online activity for the current account.
