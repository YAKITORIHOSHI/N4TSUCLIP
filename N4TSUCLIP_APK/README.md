# N4TSUCLIP for Android

Open this directory in Android Studio or build from a Bash shell. The app supports Android 7.0 and newer and includes ARM64, ARMv7, and x86-64 libraries. It uses the same pairing, message delivery, and encrypted storage as the desktop app. Android Keystore protects the cache key.

Open **Devices** and choose **LAN** for a device on the same network or VPN. Enter its IP address or hostname and compare pairing codes on both screens. Android 17 requires local network permission for this route. Choose **Online** to connect across networks. Sign in or create an account, then exchange private invites and add each other’s device. [Online setup](../docs/online.md)

**Chats** supports text, attachments, images, SVG drawings, formatted Markdown files, and reactions. The app reconnects as soon as you open it. **Clipboard** lets you copy saved items from a paired device by choosing that device as the source. Enable clipboard sync and set which peers receive your copies or can update your clipboard. **Copies include** limits a device to text, images, or files.

Sync works while the app is open. **Devices → Background sync** also puts received copies on the clipboard while the app is closed. It starts off, because it uses more battery. While it is on, a service with a permanent notification runs, also after a restart of the phone. Turning it off stops the service and its start with the phone. Copies from Online devices can take a minute to arrive in the background.

Android shows new copies only to the app in front. To send from another app, tap **Send clipboard** in Quick Settings, or in the notification while **Background sync** is on.

A new version downloads while the app is open. Select **Update** at the top to install it. Android asks for permission to install updates the first time. **Devices → Updates** turns the downloads off or checks once.

## Build

Install Android SDK Platform 37, NDK `30.0.16248370`, and JDK 25. Install Rust, Perl, and the Android Rust targets. Set `ANDROID_HOME` to your SDK directory. Set `ANDROID_NDK_HOME` if your NDK is installed outside the SDK.

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
./gradlew :app:assembleDebug
./gradlew :app:assembleRelease
```

The debug APK is ready to install from `app/build/outputs/apk/debug`. Sign the APK from `app/build/outputs/apk/release` with your release keystore before distributing it. Use the same signing key for future updates.
