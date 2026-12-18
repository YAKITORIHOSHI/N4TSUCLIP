# N4TSUCLIP email templates

Open **Authentication → Emails** in Supabase. Choose **Confirm sign up**, replace the entire subject and body with the values below, and save. The `{{ .Token }}` variable puts the one-time code in the message. Select **Resend code** in N4TSUCLIP after saving to get a fresh email. [Supabase Email Templates](https://supabase.com/dashboard/project/_/auth/templates) · [Template variables](https://supabase.com/docs/guides/auth/auth-email-templates)

Save **Reset password** the same way for both a signed-in password change and a forgotten password. The invitation and email change templates use your project's Site URL and allowed redirects. [Redirect URLs](https://supabase.com/docs/guides/auth/redirect-urls)

## Confirm sign up

**Subject** `Confirm your N4TSUCLIP email address`

The card uses N4TSUCLIP's navy and lavender palette. The email displays the published app icon as a PNG for Gmail. [Editable clipboard SVG](email/n4tsuclip-clipboard.svg) · [Email SVG support](https://www.caniemail.com/features/html-svg/)

```html
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="#1B203F"
       style="width:100%;background-color:#1B203F;">
  <tr>
    <td align="center" style="padding:28px 12px;">
      <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="#202547"
             style="width:100%;max-width:488px;background-color:#202547;border:1px solid #3F4774;border-radius:15px;border-collapse:separate;font-family:Montserrat,'Segoe UI',Arial,sans-serif;color:#F6F5FF;">
        <tr>
          <td bgcolor="#1B203F" style="padding:16px 22px;background-color:#1B203F;border-bottom:1px solid #3F4774;border-radius:14px 14px 0 0;">
            <table role="presentation" cellpadding="0" cellspacing="0" border="0">
              <tr>
                <td valign="middle">
                  <img src="https://raw.githubusercontent.com/YAKITORIHOSHI/N4TSUCLIP/b99216c45e3af1000daf21eabd68793d1758bf8c/crates/app/assets/n4tsuclip.png"
                       width="38" height="38" alt="" style="display:block;width:38px;height:38px;border:0;border-radius:10px;">
                </td>
                <td valign="middle" style="padding-left:12px;font-size:17px;line-height:24px;font-weight:700;color:#F6F5FF;">
                  N4TSUCLIP
                </td>
              </tr>
            </table>
          </td>
        </tr>
        <tr>
          <td style="padding:24px 22px 22px;">
            <h1 style="margin:0 0 10px;color:#F6F5FF;font-size:24px;line-height:30px;font-weight:700;">
              Confirm your email address
            </h1>
            <p style="margin:0 0 20px;color:#B1B8DD;font-size:15px;line-height:23px;">
              Enter this one-time code in N4TSUCLIP to finish creating your account.
            </p>
            <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" bgcolor="#1B2040"
                   style="width:100%;background-color:#1B2040;border:1px solid #746CDC;border-radius:10px;">
              <tr>
                <td align="center" style="padding:15px 10px;">
                  <p style="margin:0 0 4px;color:#B9B5FF;font-size:13px;line-height:20px;font-weight:700;">Email code</p>
                  <strong style="color:#F6F5FF;font-family:'Courier New',monospace;font-size:30px;line-height:40px;letter-spacing:4px;">{{ .Token }}</strong>
                </td>
              </tr>
            </table>
          </td>
        </tr>
        <tr>
          <td style="padding:14px 22px 16px;border-top:1px solid #3F4774;color:#B1B8DD;font-size:13px;line-height:20px;">
            If you didn’t create an account, you can ignore this email.
          </td>
        </tr>
      </table>
    </td>
  </tr>
</table>
```

## Invite user

**Subject** `You’re invited to N4TSUCLIP`

```html
<p style="background:#202547;color:#f6f5ff;padding:12px 16px;"><strong>N4TSUCLIP</strong></p>
<h2>Accept your invitation</h2>
<p>You’ve been invited to create a N4TSUCLIP account.</p>
<p><a href="{{ .ConfirmationURL }}">Accept invitation</a></p>
<p>If you weren’t expecting an invitation, you can ignore this email.</p>
```

## Magic link or OTP

**Subject** `Your N4TSUCLIP sign-in code`

```html
<p style="background:#202547;color:#f6f5ff;padding:12px 16px;"><strong>N4TSUCLIP</strong></p>
<h2>Sign in with a one-time code</h2>
<p>Enter this code in the sign-in form that requested it.</p>
<p style="font-size:24px;letter-spacing:2px;"><strong>{{ .Token }}</strong></p>
<p>If you did not request a sign-in code, you can ignore this email.</p>
```

## Change email address

**Subject** `Confirm your N4TSUCLIP email change`

```html
<p style="background:#202547;color:#f6f5ff;padding:12px 16px;"><strong>N4TSUCLIP</strong></p>
<h2>Confirm your new email address</h2>
<p>Someone requested to change the email on your N4TSUCLIP account to {{ .NewEmail }}.</p>
<p><a href="{{ .ConfirmationURL }}">Confirm email change</a></p>
<p>If you did not request this change, you can ignore this email.</p>
```

## Reset password

**Subject** `Your N4TSUCLIP password code`

```html
<p style="background:#202547;color:#f6f5ff;padding:12px 16px;"><strong>N4TSUCLIP</strong></p>
<h2>Choose a new password</h2>
<p>Enter this one-time code in N4TSUCLIP to update your password.</p>
<p style="font-size:24px;letter-spacing:2px;"><strong>{{ .Token }}</strong></p>
<p>If you did not request a password change, you can ignore this email.</p>
```

## Reauthentication

**Subject** `Verify your N4TSUCLIP account`

```html
<p style="background:#202547;color:#f6f5ff;padding:12px 16px;"><strong>N4TSUCLIP</strong></p>
<h2>Verify your identity</h2>
<p>Enter this one-time code on the verification screen to continue.</p>
<p style="font-size:24px;letter-spacing:2px;"><strong>{{ .Token }}</strong></p>
<p>If you did not request this code, you can ignore this email.</p>
```
