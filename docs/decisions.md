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

Release files keep the names that the updater expects: `UBUNTU`, `UBUNTU_ARM64`, `WINDOWS.exe`, `WINDOWS_ARM64.exe`, `N4TSUCLIP-Setup-<version>-x64.msi`, `N4TSUCLIP-Setup-<version>-arm64.msi`, and `N4TSUCLIP-Android-<version>.apk`. Tags use `v<version>`.
