# Implementation decisions

## DEC-001 · Native Rust desktop UI

**Date** 2026-12-17  
**Status** Accepted

The workspace started with the dashboard reference and no app code. The suggested Tauri route would have required GTK and WebKit development packages. Local package checks found the runtime libraries and missing development packages for `gtk+-3.0` and `webkit2gtk-4.1`. The desktop uses eframe, with Rust implementations of the UI, clipboard agent, tray, and LAN core. On Windows, wgpu renders through Direct3D 12 or Vulkan, including available software adapters. Linux and macOS use Glow. The Linux tray uses StatusNotifierItem and the Windows and macOS builds use native tray menus. [eframe platform setup](https://github.com/emilk/egui/tree/0.33.3/crates/eframe), [Windows software rasterization](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/directx-warp), [tray support](https://docs.rs/tray-icon/0.28.0/tray_icon/)

## DEC-002 · Pinned Noise identity and code comparison

**Date** 2026-12-17  
**Status** Accepted

A random installation UUID identifies each peer. The app displays an app-scoped hash of the OS machine identifier when it can read one. Pairing verifies a code derived from the Noise XX handshake on both devices and pins the peer’s X25519 static key. Both devices must approve the same session before it can establish trust. This supports devices with duplicate or unavailable hardware IDs. SQLite retains the key, trust, history, and outbox in the user’s application data directory. [Noise security and channel binding](https://noiseprotocol.org/noise.html)

## DEC-003 · IPv4 discovery and direct fallback

**Date** 2026-12-17  
**Status** Accepted

The listener binds IPv4 and IPv6 across active adapters where supported. IPv4 discovery combines DNS-SD, per-interface UDP broadcast, and a user-initiated, bounded unicast search using the app’s discovery protocol. Direct pairing accepts IP addresses and hostnames, including Tailscale addresses and MagicDNS. The sender tries known candidates in parallel and verifies the pinned key before sending an offer. [DNS-SD implementation](https://docs.rs/mdns-sd/0.23.0/mdns_sd/), [Tailscale addresses](https://tailscale.com/docs/reference/reserved-ip-addresses)

## DEC-004 · Clipboard monitoring and platform privacy

**Date** 2026-12-17  
**Status** Accepted

An independent per-user thread monitors the clipboard while the window is closed to the tray. The backend reads Windows and macOS change counters and polls on Linux. The clipboard agent fingerprints its own writes to suppress re-transmission. It filters Windows exclusion and history flags, macOS concealed and transient types, and the KDE password-manager marker before sharing or recording clipboard data.

The Ubuntu GNOME session reported no Wayland clipboard data-control protocol. The app runs through XWayland on GNOME when available and offers message entry and PNG selection for clipboard operations the compositor blocks. X11 and Wayland compositors with data control use their respective clipboard paths. [Windows clipboard formats](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats), [macOS pasteboard types](https://nspasteboard.org/), [clipboard backend](https://docs.rs/clipboard-rs/0.3.6/clipboard_rs/)

## DEC-005 · LAN and VPN delivery

**Date** 2026-12-17  
**Status** Accepted

LAN pairing supports nearby devices and routed private networks. The [Online route](online.md) uses Supabase Auth and a PostgreSQL relay for two devices on different networks. Both devices add each other’s invites before the relay accepts messages. Online transfers use an AES-SIV key derived from the paired device keys and authenticate receipts before removing items from the local outbox. The relay can see routing identifiers, timestamps, and encrypted payload sizes. The SQLite outbox stores pending transfers for both routes.

## DEC-006 · XDG login registration on Linux

**Date** 2026-12-17  
**Status** Accepted

The Linux startup smoke test set a temporary XDG config directory. The startup library wrote to the default autostart folder, so the test entry was removed and Linux now writes its desktop entry atomically under the configured XDG location. Windows and macOS use the platform startup backends. [Desktop application autostart specification](https://specifications.freedesktop.org/autostart/latest/), [Desktop entry command quoting](https://specifications.freedesktop.org/desktop-entry/latest/exec-variables.html)

## DEC-007 · Steady LAN connections

**Date** 2026-12-23  
**Status** Accepted

A review of the transport found that one missed heartbeat marked a device offline, that a device behind a firewall or NAT never received messages, and that retries waited up to a minute after a device returned. Heartbeats now run separately for each peer and tolerate a missed one. After the heartbeat reply, the peer that opened the connection collects items queued for it, so one working direction is enough. Devices older than 0.2.0 ignore this step. A returning device, a changed network adapter, and a wake from sleep all release the outbox at once. Up to six working addresses are kept for each peer.

Transfers have an idle limit in place of a total time limit. A receiver keeps the first part of an interrupted payload in memory for 20 minutes and tells the sender where to continue. Each peer has its own delivery task, and an item that a peer declines three times lets later items pass.

The Online route retries with a growing delay of up to 30 seconds, renews a rejected session, allows four minutes for each stored file part, and handles each incoming message on its own.

## DEC-008 · Updates from GitHub releases

**Date** 2026-12-23  
**Status** Accepted

The app reads the latest release of this repository over HTTPS and accepts a file only when it matches `SHA256SUMS` from the same release. Redirects may only lead to GitHub hosts. A release without `SHA256SUMS` is treated as incomplete, so upload that file last. The checksum protects against damaged and mixed-up files. It does not replace code signing, because the file and its checksum come from the same account.

A running program cannot be replaced safely on Windows. The app therefore starts a copy of itself and quits. The copy waits for the profile lock, installs, removes the package, and opens the app again. It runs the Windows Installer for installed copies and replaces the file for portable ones. A portable file must report the new version before it replaces the old one. Android installs through its package installer and only accepts an APK with the same signing key.

Release tags use `v<version>`. The updater uses `WINDOWS.exe`, `WINDOWS_ARM64.exe`, `N4TSUCLIP-Setup-<version>-x64.msi`, `N4TSUCLIP-Setup-<version>-arm64.msi`, and `N4TSUCLIP-Android-<version>.apk` for in-app installs. Linux packages use `n4tsuclip_<version>_amd64.deb` and `n4tsuclip_<version>_arm64.deb`. The package manager owns the executable under `/usr/bin`, so the app links to the release page for updates.

## DEC-009 · Images on every clipboard

**Date** 2026-12-23  
**Status** Accepted

Images failed to sync in three cases. Linux gave the copying program half a second to hand over the whole image, which large screenshots and Firefox exceed. An image file copied in a file manager was read as a path. A 12-megapixel phone photo has 12.2 million pixels and was refused.

The app now has its own X11 reader. It waits for each part instead of the whole image, and it uses XFixes to notice a new copy, so it no longer reads the clipboard again on every poll. Windows reports new copies through its clipboard listener. macOS has no such signal, so the app reads the pasteboard counter five times a second. Wayland compositors with data control are still polled. Image files are decoded, turned the way the camera held them, and sent as clipboard images. Older versions refuse images over 12 megapixels or 20 MiB, and version 0.2.0 on Linux stops answering pastes when its clipboard holds more than one X11 request, which is 16 MiB. Images are therefore scaled down to 12 megapixels and 15 MiB before sending.

Clipboards re-encode images, so the app compares pixels to recognize an image it has just sent or received. This stops an image from going back and forth when a virtual machine shares its clipboard with a host that also runs N4TSUCLIP.

## DEC-010 · Copied files, choices, and confirmation

**Date** 2026-12-23  
**Status** Accepted

A copied file travels as a conversation file with a `clipboard` mark in its header. Version 0.2.0 ignores the mark and shows the file in Conversations, so no version check is needed. The receiver writes the file to its data directory, because clipboards hold paths and not contents. Files in that directory are never shared again. An image file goes only once to a device that takes files, and that device makes the picture for its clipboard itself.

A clipboard that two paired devices share in another way, as between VirtualBox and its guest, passes a copied file on as its path in text. The other device sees a new text copy and sends it back. Since 0.3.3 a received text is not written when the clipboard already offers the same text, because that would drop the file or the formatting next to it. A text that is the full path of the file received within the last ten seconds is skipped too, and the file goes back on the clipboard once if the path replaced it. On Linux a received file no longer carries its path as text, because the shared clipboard would pass that on and replace the copied file on the sending device.

The choice of text, images, and files is stored for each peer and applies in both directions. It also filters copies that already wait in the outbox. A receiver reports applied copies in its next heartbeat, or at the end of a pull when it cannot open a connection. Online devices use the encrypted status message. Older versions ignore both.

## DEC-011 · Android in the background

**Date** 2026-12-23  
**Status** Accepted

Since Android 10, only the app in front and the keyboard can read the clipboard, while any running app can write it. **Background sync** is a switch that starts off, because it costs battery. It runs a foreground service of type `connectedDevice` that keeps the connections open and applies received copies. The service needs a permanent notification, which also holds **Send clipboard** and **Pause for 1 hour**. While the switch is off, the receiver that starts the service with the phone is disabled too, so nothing runs.

While the app is closed, the agent rests. The service sleeps until a copy arrives instead of asking for one. The phone tells its peers that it rests, and they call it once a minute instead of every 7 seconds. It stops its own heartbeats while they do, asks the Online relay once a minute, and holds no wake lock. A copy still arrives at once, because the sender calls the phone. A phone that nobody can call collects its items every 20 seconds. Devices on 0.2.0 ignore the hint and keep calling every 7 seconds.

Sending opens an invisible window that has focus for a moment, reads the clipboard, and closes. The Quick Settings tile does the same. From Android 12 on it is an active tile, because Android loads the app of any other tile when Quick Settings shows it, also after a restart of the phone. Before Android 12 the state of an active tile is not remembered, so it stays an ordinary one there. Android can delay deliveries while the phone sleeps. [Clipboard access in Android 10](https://developer.android.com/about/versions/10/privacy/changes#clipboard-data), [connected device services](https://developer.android.com/develop/background-work/services/fgs/service-types#connected-device)

## DEC-012 · Quick panel shortcuts and pasting

**Date** 2026-12-23  
**Status** Accepted

The panel is a second window of the running app, so it shares the encrypted store and clipboard agent. It opens on the clipboard tab, like the Windows panel.

Windows reserves Win+V and refuses to register it for other apps. A low-level keyboard hook on its own thread takes only that combination and passes on every other key. An unassigned key press in between keeps Start closed when Win is released. Nothing changes in the registry, so Windows has its shortcut back as soon as the hook ends. Windows does not show an app's hook the keys typed into programs that run as administrator. Emoji, kaomoji, and symbols are typed as Unicode input, which leaves the clipboard alone. Copies and GIFs are pasted with Ctrl+V.

X11 desktops use a key grab. Cinnamon holds the Super key for its menu and replays the keys that follow, and replayed keys skip grabs on the root window. The app therefore also grabs the shortcut on the window in use. Wayland desktops use the GlobalShortcuts portal, which asks the user once. The panel opens there when the shortcut is let go. GNOME keeps that release to itself, so a window that has the keyboard before then sees a letter that never comes up and repeats it without end. Pasting there goes through the RemoteDesktop portal, limited to the keyboard. Each paste opens and closes its own session, so the desktop does not show a permanent remote control indicator. [Global shortcuts portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html), [Remote desktop portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)

Local copies are recorded while sync is paused only after the user turns that on. Pinned copies are exempt from trimming, up to 50.

## DEC-013 · GIFs from GIPHY

**Date** 2026-12-23  
**Status** Accepted

GIPHY requires apps to call it directly and does not allow a relay server, stored copies, or reordered results. The app shows “Powered By GIPHY” with every result, keeps results in memory, and remembers recent GIFs by id. A chosen GIF is saved in the profile until the next start, because chats paste it as a file. [GIPHY API](https://developers.giphy.com/docs/api/)

The key for released apps comes from a repository secret at build time and never enters the source. Anyone can extract it from the app, so it gives access to GIF search only. All users share its hourly limit until GIPHY approves the app for production. Searches wait until typing stops for 0.6 seconds, and trending GIFs reload after 15 minutes at the earliest. A key saved by the user takes priority.
