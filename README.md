# N4TSUCLIP

N4TSUCLIP syncs clipboards, private conversations, and files between desktop and Android devices over LAN, VPN, or an encrypted Online relay.

## Screenshots

### Desktop

[![Conversations on Linux showing a shared SVG, replies, and a reaction](docs/images/v0.3.2/desktop-conversations.png)](docs/images/v0.3.2/desktop-conversations.png)

### Quick panel

<p>
  <a href="docs/images/v0.3.2/quick-panel-gifs.png"><img src="docs/images/v0.3.2/quick-panel-gifs.png" width="360" alt="Quick panel with three columns of GIF previews and a visible scrollbar"></a>
  <a href="docs/images/v0.3.2/quick-panel-clipboard.png"><img src="docs/images/v0.3.2/quick-panel-clipboard.png" width="360" alt="Quick panel with recent clipboard copies and pin controls"></a>
</p>

### Android

<p>
  <a href="docs/images/v0.3.2/android-chats.png"><img src="docs/images/v0.3.2/android-chats.png" width="232" alt="Android Chats showing a shared SVG and replies over LAN"></a>
  <a href="docs/images/v0.3.2/android-clipboard.png"><img src="docs/images/v0.3.2/android-clipboard.png" width="232" alt="Android Clipboard showing text copied from a paired desktop"></a>
  <a href="docs/images/v0.3.2/android-devices.png"><img src="docs/images/v0.3.2/android-devices.png" width="232" alt="Android Devices showing the paired desktop and clipboard content filters"></a>
</p>

## Run

Get the installer and portable executables from [the latest GitHub release](https://github.com/YAKITORIHOSHI/N4TSUCLIP/releases/latest).

On Windows 10 or 11 x64, run the installer ending in `-x64.msi`. On Windows 11 ARM64, use the one ending in `-arm64.msi`. Select **Install**, then open **N4TSUCLIP** from Start. The installer sets up the app for the current user. `WINDOWS.exe` and `WINDOWS_ARM64.exe` are the portable alternatives for the respective architectures. The Windows app renders through Direct3D 12 or Vulkan and can use software adapters exposed by those runtimes.

Windows builds are currently unsigned. SmartScreen may show an unknown-publisher or reputation warning. The release includes `SHA256SUMS` for checking downloaded files with `Get-FileHash`. [Microsoft’s SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)

On Ubuntu and Linux Mint, download the Linux package ending in `_amd64.deb` for x64 or `_arm64.deb` for ARM64. Open the downloaded file in your package installer, or install it from the download directory:

```sh
sudo apt install ./n4tsuclip_*_amd64.deb
```

Then open **N4TSUCLIP** from your applications menu. The release builds target Ubuntu 22.04 or newer on amd64 and 24.04 or newer on ARM64.

On Android 7.0 or later, download the `N4TSUCLIP-Android` APK from the release and open it on your device. Install it over an existing release to keep your profile and conversations. Open **Devices** to choose **LAN** or **Online**. On Android 17, use **Allow local network** before pairing over LAN. The Android app syncs while it is open. **Background sync** under **Devices** also receives copies while it is closed, and uses more battery. [Android source and build instructions](N4TSUCLIP_APK/README.md)

To build from source, install Rust 1.92 or newer, Perl, and a native C toolchain for the bundled SQLCipher and OpenSSL build. Use the Visual Studio C++ Build Tools and a native Perl on Windows, the Xcode Command Line Tools on macOS, or a C compiler and a desktop OpenGL stack on Linux.

```sh
cargo run --locked
```

Build a release executable with `cargo build --release --locked`. Find it at `target/release/n4tsuclip` on Linux and macOS or `target/release/n4tsuclip.exe` on Windows. Run `./scripts/bundle-macos.sh` on macOS to build `dist/N4TSUCLIP.app` with the local network and Bonjour permission descriptions.

Build the Windows installers with `wixl` 0.106 and `msitools` after placing the native Windows executables at `LAUNCHER/WINDOWS.exe` and `LAUNCHER/WINDOWS_ARM64.exe`.

```sh
bash packaging/windows/build-msi.sh x64
bash packaging/windows/build-msi.sh arm64
```

To package a native Linux release build, use `bash packaging/linux/build-deb.sh amd64 target/release/n4tsuclip dist`. Pass `arm64` for a native ARM64 build.

## Connect two devices

1. Launch N4TSUCLIP on both devices. On desktop, open **Pair device**. On Android, open **Devices**.
2. Choose **LAN** for a nearby or VPN-reachable device. Select the device or enter its address, then compare the full code and confirm on both devices. Choose **Online** for a device on another network. Sign in or create an account, then exchange Online invites privately and add each other’s device. [Online setup](docs/online.md)
3. Open **Conversations** and select the paired device. Type a message, choose **Attach file**, or paste a copied image into the composer. Text and attachments from the same send share a message bubble on updated desktops. Select **Send** or press **Alt+Enter**. Press **Enter** for a new line. Chats render Markdown. A shared `.md` file appears formatted in its message, with the file below it. Select the file to save it. A shared SVG appears as an image. Selecting a plain-text attachment opens a preview. Select **⋮** next to a message for its timestamp, delivery status, reactions, and available actions.
4. For automatic sync, turn on **Clipboard sync** and enable **Send my new copies** for the relevant device under **Devices**. On the receiving device, enable sync and select **Apply received copies** if you want incoming clips to replace its system clipboard. To reuse a previously shared clip, open **Clipboard history**, select its source device, and copy the item. Copied images and files sync the same way and can be pasted on the receiving device. **Copies include** on each device card chooses text, images, or files for that device, in both directions. **Last copy** on the dashboard shows which devices have your latest copy on their clipboard.
5. Enable **Start at login** in **Settings** for the per-user background agent. On desktops with a system tray, closing the window can leave the agent running. Reopen it from the tray or launch the app again.

On Windows, notifications show the N4TSUCLIP icon. Click the notification or **Open N4TSUCLIP** to bring the running app's window forward.

On Windows and Linux, use the N4TSUCLIP title bar to minimize, maximize, restore, or close the window. Drag the title bar to move it, double-click it to maximize or restore it, or drag a window edge to resize. The Close button follows the **Close to tray** setting.

TCP uses port **47473** by default on IPv4 and, when available, IPv6. Local discovery uses IPv4 mDNS and UDP. The SQLite outbox retries queued items when the selected route becomes available. If another program uses the port, N4TSUCLIP moves to one of the next nine ports and paired devices follow. Only one of two devices needs to accept connections, because the other collects its messages over the connection it opens. An interrupted file continues where it stopped when both devices run 0.2.0 or later.

The **Pair a device** dialog lists this device's usable addresses and listening port. For Tailscale, enter the other device’s `100.x.x.x` or Tailscale IPv6 address. Use the other device’s routed private address with VPNs such as WireGuard or ZeroTier. [Tailscale addresses](https://tailscale.com/docs/reference/reserved-ip-addresses)

In Conversations, **Sent** means the payload left your device and is awaiting acknowledgment. **Delivered** means the recipient’s app saved it. **Seen** means it appeared in their focused conversation. Both devices need 0.1.7 or later to exchange reactions and seen receipts.

Use **Unsent for me** to remove a message from your own conversation. **Unsent for all** queues removal for the paired device and retries after a reconnect. Both devices need 0.1.9 or later for message removal to sync. The Online setup guide covers the encrypted removal inbox and automatic attachment downloads. [Online setup](docs/online.md)

## Share new copies with every paired device

In **Settings → Clipboard and background**, enable **Share new copies with all paired devices** on the device doing the copying. Each device still gets only the kinds that **Copies include** allows.

## Paste copied images and files

Copy text, an image, or one file. Text and images appear in **Clipboard history** on each device. Files appear in **Conversations** too, where recipients can save a copy. With **Apply received copies** on, a received file can be pasted into a folder or an app. An image file arrives as both the file and its picture, so it can also be pasted into documents and chats. A device that takes images but no files gets only the picture.

VirtualBox and remote desktop programs that share the clipboard pass a copied file on as its path in plain text. N4TSUCLIP keeps the file on the clipboard when that path comes back. Update both devices to 0.3.3 or later for this.

Folders, several files at once, and files with a `.zip` extension are skipped. Manual attachments still accept any single file type. Devices on 0.2.0 or earlier find copied files in **Conversations** only.

To paste a received file, N4TSUCLIP keeps it unencrypted under `clipboard/` in its data directory. It keeps the latest three files and removes them after a day, the next time the app starts or another file arrives.

**Pause for 15 minutes** and **Pause for 1 hour** in the tray menu and next to the dashboard switch turn sync back on by themselves. Copies made during a pause stay on that device. Pausing **Automatic clipboard sync** pauses queued clipboard transfers. Turning off **Share new copies with all paired devices** pauses transfers queued by that switch. You can cancel a queued file in its conversation.

## Quick panel

Press **Win+V** on Windows or **Super+Z** on Linux while N4TSUCLIP runs. A small window opens with six tabs: recent and favorite picks, emoji, GIFs, kaomoji, symbols, and clipboard history. Start typing to search. Use the arrow keys and **Enter** to choose, **Ctrl+Tab** or **Ctrl+1** to **Ctrl+6** to change tabs, and **Esc** to close. Right-click a pick to keep it as a favorite. Pin a copy to keep it through **Clear all**. The pin at the top keeps the window open.

A choice goes straight into the app you were using. Turn off **Settings → Quick panel → Paste for me** to only copy it.

- **Windows:** N4TSUCLIP answers Win+V in place of the Windows panel. Windows gets the shortcut back when you turn it off in **Settings → Quick panel** or quit the app. While an app that runs as administrator is in front, Win+V still opens the Windows panel.
- **GNOME and KDE on Wayland:** the desktop asks once to add Super+Z. **Paste for me** starts off, because the desktop also asks before an app may press keys. The panel opens in the middle of the screen, because Wayland does not tell apps where the pointer is.
- **X11 desktops, such as Cinnamon on Linux Mint:** the panel opens next to the pointer and needs no setup.
- **Other desktops and macOS:** run `n4tsuclip --panel` from a keyboard shortcut of your own.

The clipboard tab lists copies while sync is on. To keep copies on this device while sync is paused, select **Turn on** in that tab.

GIFs come from [GIPHY](https://giphy.com), which receives your search words. Released apps include an API key that everyone shares, with an hourly limit. To use your own, create one at [developers.giphy.com](https://developers.giphy.com) and save it in **Settings → Quick panel**. It is stored in `~/.config/n4tsuclip/giphy.key` on Linux and `%APPDATA%\n4tsuclip\giphy.key` on Windows.

## Updates

N4TSUCLIP checks this project's latest GitHub release shortly after it starts and every six hours. It downloads the file for your system and compares it with the release's `SHA256SUMS`. **Update to …** then appears at the top of the window. Selecting it closes the app, installs the new version, opens it again, and deletes the downloaded file. While the window is closed to the tray, a ready update installs itself after a minute. Profiles that need a passphrase wait for you to start the update.

Turn off **Settings → Updates → Update automatically** to stop the checks. **Check for updates** still looks once when you select it. The Windows installer and portable Windows app update in place. On Android, select **Update** and allow N4TSUCLIP to install updates the first time. Linux packages, macOS, and builds from source link to the release page. Install a newer `.deb` over the current package to update it.

If you previously ran `UBUNTU` or `UBUNTU_ARM64`, quit that copy, install the `.deb`, then run `/usr/bin/n4tsuclip` once to switch the application menu to the packaged copy. If the old copy started at login, switch **Start at login** off and back on in the packaged app.

Update from 0.1.9 or earlier by installing the newest version yourself once.

## Privacy and limits

Saved peer addresses, connection checks, device keys, clipboard history, attachments, and the outbox live in a SQLCipher-encrypted cache. On first launch, existing profiles migrate to encrypted storage. N4TSUCLIP keeps the cache key in the system keychain when available. If a new profile needs a passphrase, choose one during setup and enter it when the app starts. Password-protected profiles use Argon2id to derive the cache key. [SQLCipher documentation](https://www.zetetic.net/sqlcipher/sqlcipher-api/), [Argon2 specification](https://www.rfc-editor.org/rfc/rfc9106)

Both devices write the same encrypted `.json` file under `conversations/` in their respective app data directories after delivery completes. It contains messages and attachment metadata. The attachment contents live in each device’s encrypted cache. [AES-SIV specification](https://www.rfc-editor.org/rfc/rfc5297)

**Back up** in desktop Conversations opens the Documents folder in the folder picker and exports the selected chat into a new `BACKUP-…` folder. It contains readable, unencrypted `conversation.json`, images under `imgs/`, and other attachments under `files/`. The backup includes queued messages. The composer pauses while the export runs.

LAN transfers travel inside Noise-encrypted sessions. Online devices encrypt messages, attachments, and clipboard payloads before uploading them. Both routes require the paired device key. Discovery advertises the device name, installation ID, and network endpoint to the LAN. The system ID hint stays local.

Automatic clipboard sync starts paused. N4TSUCLIP skips Windows clipboard privacy flags, macOS concealed and transient pasteboard types, and the KDE password-manager hint. Clipboard data without a privacy marker follows the sync settings you choose. Messages are sent explicitly and received messages stay in history until you copy them.

SVG files are drawn as pixels. Their scripts never run, and links to other files or websites stay closed. Drawings and formatted documents read up to 1 MiB, and a message shows up to 96 KiB of a document.

Text is capped at 1 MiB and clipboard PNGs at 20 MiB and 12 megapixels. A larger copied image is scaled down to fit. A copied GIF arrives as its first frame. Files are capped at 64 MiB each. Completed clipboard history retains up to 250 items or 160 MiB of payloads. The outbox holds up to 128 deliveries or 128 MiB of queued payloads. An all-device transfer counts once toward the byte limit. Conversations and their attachments are retained in the profile.

On GNOME Wayland, the XWayland bridge can require window focus to read copied items. Manual message entry, PNG selection, and LAN delivery remain available. See [LAN diagnostics](docs/diagnostics.md) for platform and router checks.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Use `cargo run --locked -- --data-dir /path/to/test-profile --port 47474` to run a second profile for local testing. The app package owns desktop integration. The core package owns discovery, pairing, transport, and SQLite. [Implementation decisions](docs/decisions.md)

The quick panel draws kaomoji and symbols with a small font cut from Noto Sans. To change either list, edit `crates/app/assets/kaomoji.txt` or the list in `scripts/make-panel-assets.py`, then run that script with the Noto fonts and `fonttools`.

GIF search in your own builds uses `N4TSUCLIP_GIPHY_KEY` from the build environment, or the key file described above. The release workflow reads it from the repository secret with the same name.

The desktop picker uses an atlas generated from [Noto Color Emoji 2.051](https://github.com/googlefonts/noto-emoji/tree/v2.051) and [Unicode Emoji 17.0 test data](https://www.unicode.org/Public/17.0.0/emoji/emoji-test.txt). To regenerate it, run `python3 scripts/make-emoji-atlas.py /path/to/NotoColorEmoji.ttf /path/to/emoji-test.txt` with Pillow built with RAQM.
