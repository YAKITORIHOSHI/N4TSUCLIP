# LAN diagnostics

1. Open N4TSUCLIP on both devices. **Pair a device** and **LAN diagnostics → Network adapters** let you copy IPv4 and private IPv6 addresses, including those on VPN interfaces.
2. From one device, paste the other device’s endpoint into **Test connection**. A successful encrypted handshake confirms that TCP traffic reaches N4TSUCLIP. Pairing then verifies the displayed code.
3. If direct TCP works and discovery is empty, use **Search subnet** or pair by address. Subnet search sends app discovery packets on UDP port 47473 to nearby addresses on directly attached networks. On larger networks it searches the local /24, with a total cap of 600 addresses.
4. If TCP times out, check the port in both host firewalls and confirm the devices can communicate across Wi-Fi and Ethernet. Guest networks, VLAN separation, and AP/client isolation can block unicast too. Disable isolation only for a LAN you administer and want to bridge.

For Tailscale, use the other device’s Tailscale IP or MagicDNS name in **Test connection** and **Pair device**. Direct pairing and delivery need TCP to the app’s listening port. Check that the devices can reach each other under the tailnet’s access rules. [Connect to devices on Tailscale](https://tailscale.com/docs/how-to/connect-to-devices)

A VirtualBox guest using the default NAT can show `10.0.2.15` even when the host cannot initiate a connection to that address. If both devices are on Tailscale, pair using the guest’s Tailscale address. VirtualBox also supports a bridged or host-only adapter, or a forwarded TCP port if you need the host to reach the guest through NAT. [VirtualBox networking modes](https://www.virtualbox.org/manual/ch06.html#network_nat)

On Windows, the diagnostics page reports the active network profile categories when Windows exposes them. Set a trusted LAN to the **Private** profile and allow N4TSUCLIP through Windows Defender Firewall for that profile. On macOS, run the app bundle and grant Local Network access under **System Settings → Privacy & Security**. On Linux, check the active firewall rules for the app’s TCP and UDP ports. [Windows network profiles](https://learn.microsoft.com/en-us/powershell/module/netconnection/get-netconnectionprofile), [macOS local network access](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)

Messages can still arrive when only one of the two devices accepts connections. The other one collects them with its next heartbeat, within about seven seconds. A device that shows as reachable while **Test connection** fails is usually in this state.

For an offline peer, open **Clipboard history → Outbox** to see queued items. Hover over **Queued** for the last delivery error and use **Retry outbox** after changing network settings. A changed key at a saved address indicates a different installation or a reused address. Compare the pairing code with the intended device before trusting it again.

**Connection checks** shows ten results per page. Each entry shows the date and time in UTC when this device recorded the result. The app keeps the latest 100 checks.

## Verification coverage

The Rust tests cover code comparison, pair rejection, changed keys, retry deduplication, disconnected outbox delivery, messages, copied text, chunked PNGs, and payload limits. The Linux desktop smoke test used separate profiles and X11 clipboard sessions to pair over the host’s LAN address, deliver a message, sync text and a PNG with no echo, and pause automatic sync. The GNOME tray registered a background instance and its LAN listener stayed active with the window hidden. A separate XDG profile verified that Start at login writes a valid desktop entry and removes it when disabled.

The Windows x64 GNU target passed a Clippy check and linked successfully. Physical Wi-Fi-to-Ethernet and native Windows and macOS desktop checks still require those environments.

The Windows x64 build was also tested under Wine with Vulkan. Closing to the tray kept the LAN listener active. Relaunching and the tray Open command restored the window. Tray Quit, the dashboard power button, and window close with Close to tray disabled all released the listener and exited the process.

## Windows installer checks with Wine

Run installer checks in a separate test shell with a temporary Wine prefix and temporary XDG directories. Wine writes Linux shortcuts and menu files to the XDG directories. [Wine menu exporter](https://github.com/wine-mirror/wine/blob/wine-10.0/programs/winemenubuilder/winemenubuilder.c)

```bash
wine_test_dir=$(mktemp -d)
export WINEPREFIX="$wine_test_dir/prefix"
export XDG_CONFIG_HOME="$wine_test_dir/config"
export XDG_DATA_HOME="$wine_test_dir/data"
wine msiexec /i LAUNCHER/N4TSUCLIP-Setup-0.1.6-x64.msi
```

If **All Apps** already shows N4TSUCLIP twice, check for a Wine launcher under `~/.local/share/applications/wine/Programs/`. Confirm that its `Exec` points to the old test prefix, then set `NoDisplay=true` in the file's `[Desktop Entry]` section to hide it.
