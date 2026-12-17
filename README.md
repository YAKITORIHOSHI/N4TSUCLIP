# N4TSUCLIP

N4TSUCLIP is a Rust desktop app for clipboard sync, private conversations, and file sharing between devices on a LAN or VPN. Its dashboard uses the indigo palette, navigation rail, activity chart, and network panel from the supplied design reference.

## Run

Get the installer and portable executables from [GitHub Releases](https://github.com/YAKITORIHOSHI/N4TSUCLIP/releases). The paths below refer to copies kept in the local `LAUNCHER` folder.

On Windows x64, open `LAUNCHER/N4TSUCLIP-Setup-0.1.4-x64.msi` and select **Install**. After setup finishes, launch **N4TSUCLIP** from Start. The installer sets up the app for the current user. `LAUNCHER/WINDOWS.exe` is the portable Windows release. The Windows app renders through Direct3D 12 or Vulkan and can use software adapters exposed by those runtimes.

Run `./LAUNCHER/UBUNTU` on Linux x64 or `./LAUNCHER/UBUNTU_ARM64` on Linux ARM64. The first launch registers N4TSUCLIP and its icon in the desktop application menu so you can pin it to the dock. Keep the executable at the location you launch it from, or run it again after moving it. The Linux releases use glibc 2.39 and the system's desktop OpenGL libraries.

To build from source, install Rust 1.92 or newer, Perl, and a native C toolchain for the bundled SQLCipher and OpenSSL build. Use the Visual Studio C++ Build Tools and a native Perl on Windows, the Xcode Command Line Tools on macOS, or a C compiler and a desktop OpenGL stack on Linux.

```sh
cargo run --locked
```

Build a release executable with `cargo build --release --locked`. Find it at `target/release/n4tsuclip` on Linux and macOS or `target/release/n4tsuclip.exe` on Windows. Run `./scripts/bundle-macos.sh` on macOS to build `dist/N4TSUCLIP.app` with the local network and Bonjour permission descriptions.

Build the Windows x64 installer with `wixl` after placing the Windows release at `LAUNCHER/WINDOWS.exe`.

```sh
wixl --ext ui -a x64 -o LAUNCHER/N4TSUCLIP-Setup-0.1.4-x64.msi packaging/windows/installer.wxs
python3 packaging/windows/check-tab-order.py LAUNCHER/N4TSUCLIP-Setup-0.1.4-x64.msi
```

## Connect two devices

1. Launch N4TSUCLIP on both devices. Click **Pair device** and select the nearby device. You can also enter its IP address, its hostname, or a device ID that discovery has already found. Use `IP:port`, `[IPv6]:port`, or `hostname:port` for a custom port.
2. Compare the full code shown on both screens. Click **Codes match** on both devices.
3. Open **Conversations** and select the paired device. Send a message or choose **Attach file**. To share a screenshot or another copied bitmap, copy the image and choose **Send clipboard image**. Both devices can use **View image** on the resulting PNG and **Copy image** to put it back on the clipboard. Use **Save as** to save an attachment.
4. For automatic sync, turn on **Clipboard sync** and enable **Send my new copies** for the relevant device under **Devices**. On the receiving device, enable sync and select **Apply received copies** if you want incoming clips to replace its system clipboard.
5. Enable **Start at login** in **Settings** for the per-user background agent. On desktops with a system tray, closing the window can leave the agent running. Reopen it from the tray or launch the app again.

TCP uses port **47473** by default on IPv4 and, when available, IPv6. Local discovery uses IPv4 mDNS and UDP. A durable SQLite outbox retries queued items after a peer becomes reachable.

For Tailscale, enter the other device’s `100.x.x.x` address, Tailscale IPv6 address, or MagicDNS name in **Pair device**. Use the other device’s routed private address with VPNs such as WireGuard or ZeroTier. **LAN diagnostics → Network adapters** lists addresses to copy. [Tailscale addresses](https://tailscale.com/docs/reference/reserved-ip-addresses), [MagicDNS](https://tailscale.com/docs/features/magicdns)

## Share new copies with every paired device

In **Settings → Clipboard and background**, enable **Share new copies with all paired devices** on the device doing the copying. Copy text, an image, or a single file. Text and images appear in **Clipboard history** on each device. Files appear in **Conversations**, where recipients can save a copy. This mode skips folders, multiple-file selections, and files with a `.zip` extension. Manual attachments still accept any single file type.

Pausing **Automatic clipboard sync** pauses queued clipboard transfers. Turning off **Share new copies with all paired devices** pauses transfers queued by that switch. You can cancel a queued file in its conversation.

## Privacy and limits

Saved peer addresses, connection checks, device keys, clipboard history, attachments, and the outbox live in a SQLCipher-encrypted cache. On first launch, existing profiles migrate to encrypted storage. N4TSUCLIP keeps the cache key in the system keychain when available. If a new profile needs a passphrase, choose one during setup and enter it when the app starts. Password-protected profiles use Argon2id to derive the cache key. [SQLCipher documentation](https://www.zetetic.net/sqlcipher/sqlcipher-api/), [Argon2 specification](https://www.rfc-editor.org/rfc/rfc9106)

Both devices write the same encrypted `.json` file under `conversations/` in their respective app data directories after delivery completes. **Copy archive path** in Conversations gives the local path. The archive contains messages and attachment names, sizes, and checksums. Attachment contents live in each device's encrypted cache and can be saved from the conversation. Queued items enter the shared archive after delivery. [AES-SIV specification](https://www.rfc-editor.org/rfc/rfc5297)

Clipboard transfers, conversation messages, attachments, and delivery acknowledgments travel inside Noise-encrypted sessions. Transfer authorization requires a paired public key. Discovery advertises the device name, installation ID, and network endpoint to the LAN. The system ID hint stays local.

Automatic clipboard sync starts paused. N4TSUCLIP skips Windows clipboard privacy flags, macOS concealed and transient pasteboard types, and the KDE password-manager hint. Clipboard data without a privacy marker follows the sync settings you choose. Messages are sent explicitly and received messages stay in history until you copy them.

Text is capped at 1 MiB and clipboard PNGs at 20 MiB and 12 megapixels. Files are capped at 64 MiB each. Completed clipboard history retains up to 250 items or 160 MiB of payloads. The outbox holds up to 128 deliveries or 128 MiB of queued payloads. An all-device transfer counts once toward the byte limit. Conversations and their attachments are retained in the profile.

On GNOME Wayland, the XWayland bridge can require window focus to read copied items. Manual message entry, PNG selection, and LAN delivery remain available. See [LAN diagnostics](docs/diagnostics.md) for platform and router checks.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Use `cargo run --locked -- --data-dir /path/to/test-profile --port 47474` to run a second profile for local testing. The app package owns desktop integration. The core package owns discovery, pairing, transport, and SQLite. Supabase integration is deferred. [Implementation decisions](docs/decisions.md)
