# N4TSUCLIP

N4TSUCLIP is a Rust desktop app for clipboard sync, private conversations, and file sharing between devices on the same LAN. Its dashboard uses the indigo palette, navigation rail, activity chart, and network panel from the supplied design reference.

## Run

Get the installer and portable executables from [GitHub Releases](https://github.com/YAKITORIHOSHI/N4TSUCLIP/releases). The paths below refer to copies kept in the local `LAUNCHER` folder.

On Windows x64, open `LAUNCHER/N4TSUCLIP-Setup-0.1.3-x64.msi` and select **Install**. After setup finishes, launch **N4TSUCLIP** from Start. The installer sets up the app for the current user. `LAUNCHER/WINDOWS.exe` is the portable Windows release. The Windows app renders through Direct3D 12 or Vulkan and can use software adapters exposed by those runtimes.

Run `./LAUNCHER/UBUNTU` on Linux x64 or `./LAUNCHER/UBUNTU_ARM64` on Linux ARM64. The Linux releases use glibc 2.39 and the system's desktop OpenGL libraries.

To build from source, install Rust 1.92 or newer, Perl, and a native C toolchain for the bundled SQLCipher and OpenSSL build. Use the Visual Studio C++ Build Tools and a native Perl on Windows, the Xcode Command Line Tools on macOS, or a C compiler and a desktop OpenGL stack on Linux.

```sh
cargo run --locked
```

Build a release executable with `cargo build --release --locked`. Find it at `target/release/n4tsuclip` on Linux and macOS or `target/release/n4tsuclip.exe` on Windows. Run `./scripts/bundle-macos.sh` on macOS to build `dist/N4TSUCLIP.app` with the local network and Bonjour permission descriptions.

Build the Windows x64 installer with `wixl` after placing the Windows release at `LAUNCHER/WINDOWS.exe`.

```sh
wixl --ext ui -a x64 -o LAUNCHER/N4TSUCLIP-Setup-0.1.3-x64.msi packaging/windows/installer.wxs
python3 packaging/windows/check-tab-order.py LAUNCHER/N4TSUCLIP-Setup-0.1.3-x64.msi
```

## Connect two devices

1. Launch N4TSUCLIP on both devices. Click **Pair device** and select the nearby device. You can also enter the IPv4 address shown on its dashboard. Use `IP:port` for a custom listening port or enter a device ID that discovery has already found.
2. Compare the full code shown on both screens. Click **Codes match** on both devices.
3. Open **Conversations** and select the paired device. Send a message or choose **Attach file**. Use **Save as** on a file in the conversation to save a copy. Update both devices to use Conversations.
4. For automatic sync, turn on **Clipboard sync** and enable **Send my new copies** for the relevant device under **Devices**. On the receiving device, enable sync and select **Apply received copies** if you want incoming clips to replace its system clipboard.
5. Enable **Start at login** in **Settings** for the per-user background agent. On desktops with a system tray, closing the window can leave the agent running. Reopen it from the tray or launch the app again.

The LAN listener uses IPv4 TCP and UDP port **47473** by default. mDNS, UDP broadcast, subnet discovery, and direct addresses work without internet access. A durable SQLite outbox retries queued items after a peer becomes reachable.

## Privacy and limits

Saved peer addresses, connection checks, device keys, clipboard history, attachments, and the outbox live in a SQLCipher-encrypted cache. On first launch, existing profiles migrate to encrypted storage. N4TSUCLIP keeps the cache key in the system keychain when available. If a new profile needs a passphrase, choose one during setup and enter it when the app starts. Password-protected profiles use Argon2id to derive the cache key. [SQLCipher documentation](https://www.zetetic.net/sqlcipher/sqlcipher-api/), [Argon2 specification](https://www.rfc-editor.org/rfc/rfc9106)

Both devices write the same encrypted `.json` file under `conversations/` in their respective app data directories after delivery completes. **Copy archive path** in Conversations gives the local path. The archive contains messages and attachment names, sizes, and checksums. Attachment contents live in each device's encrypted cache and can be saved from the conversation. Queued items enter the shared archive after delivery. [AES-SIV specification](https://www.rfc-editor.org/rfc/rfc5297)

Clipboard transfers, conversation messages, attachments, and delivery acknowledgments travel inside Noise-encrypted sessions. Transfer authorization requires a paired public key. Discovery advertises the device name, installation ID, and network endpoint to the LAN. The system ID hint stays local.

Automatic clipboard sync starts paused. N4TSUCLIP skips Windows clipboard privacy flags, macOS concealed and transient pasteboard types, and the KDE password-manager hint. Clipboard data without a privacy marker follows the sync settings you choose. Messages are sent explicitly and received messages stay in history until you copy them.

Text is capped at 1 MiB and clipboard PNGs at 20 MiB and 12 megapixels. Conversations accept any file type, up to 64 MiB per attachment. Completed clipboard history retains up to 250 items or 160 MiB of payloads. The outbox holds up to 128 items or 128 MiB. Conversations and their attachments are retained in the profile.

On GNOME Wayland, the XWayland bridge can require window focus to read copied items. Manual message entry, PNG selection, and LAN delivery remain available. See [LAN diagnostics](docs/diagnostics.md) for platform and router checks.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Use `cargo run --locked -- --data-dir /path/to/test-profile --port 47474` to run a second profile for local testing. The app package owns desktop integration. The core package owns discovery, pairing, transport, and SQLite. Supabase integration is deferred. [Implementation decisions](docs/decisions.md)
