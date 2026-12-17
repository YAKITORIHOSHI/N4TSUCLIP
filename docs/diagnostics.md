# LAN diagnostics

1. Open N4TSUCLIP on both devices. The **Devices** page shows the preferred local IPv4 endpoint. **LAN diagnostics** lists every active IPv4 adapter.
2. From one device, paste the other device’s endpoint into **Test connection**. A successful encrypted handshake confirms that TCP traffic reaches N4TSUCLIP. Pairing then verifies the displayed code.
3. If direct TCP works and discovery is empty, use **Search subnet** or pair by address. Subnet search sends app discovery packets on UDP port 47473 to nearby addresses on directly attached networks. On larger networks it searches the local /24, with a total cap of 600 addresses.
4. If TCP times out, check the port in both host firewalls and confirm the devices can communicate across Wi-Fi and Ethernet. Guest networks, VLAN separation, and AP/client isolation can block unicast too. Disable isolation only for a LAN you administer and want to bridge.

On Windows, the diagnostics page reports the active network profile categories when Windows exposes them. Set a trusted LAN to the **Private** profile and allow N4TSUCLIP through Windows Defender Firewall for that profile. On macOS, run the app bundle and grant Local Network access under **System Settings → Privacy & Security**. On Linux, check the active firewall rules for the app’s TCP and UDP ports. [Windows network profiles](https://learn.microsoft.com/en-us/powershell/module/netconnection/get-netconnectionprofile), [macOS local network access](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)

For an offline peer, open **Clipboard history → Outbox** to see queued items. Hover over **Queued** for the last delivery error and use **Retry outbox** after changing network settings. A changed key at a saved address indicates a different installation or a reused address. Compare the pairing code with the intended device before trusting it again.

## Verification coverage

The Rust tests cover code comparison, pair rejection, changed keys, retry deduplication, disconnected outbox delivery, messages, copied text, chunked PNGs, and payload limits. The Linux desktop smoke test used separate profiles and X11 clipboard sessions to pair over the host’s LAN address, deliver a message, sync text and a PNG with no echo, and pause automatic sync. The GNOME tray registered a background instance and its LAN listener stayed active with the window hidden. A separate XDG profile verified that Start at login writes a valid desktop entry and removes it when disabled.

The Windows x64 GNU target passed a Clippy check and linked successfully. Physical Wi-Fi-to-Ethernet and native Windows and macOS desktop checks still require those environments.
