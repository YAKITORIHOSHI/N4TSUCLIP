//! Puts a panel choice into the app that was in use before the panel opened.

use anyhow::Result;
use n4tsuclip_core::Store;

/// The window that had the keyboard when the shortcut was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target(pub isize);

/// Where the panel belongs on the screen, in physical pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    pub anchor: Option<(i32, i32)>,
    /// Left, top, right, and bottom of the free screen area around the anchor.
    pub area: Option<[i32; 4]>,
}

pub use platform::*;

#[cfg(target_os = "windows")]
mod platform {
    use std::{
        mem, thread,
        time::{Duration, Instant},
    };

    use anyhow::ensure;
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromPoint,
        },
        System::Threading::GetCurrentProcessId,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                KEYEVENTF_UNICODE, SendInput, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RWIN,
                VK_SHIFT, VK_V,
            },
            WindowsAndMessaging::{
                GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
                GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
            },
        },
    };

    use super::*;

    /// Windows lets a desktop app send input without a permission step.
    pub fn needs_permission() -> bool {
        false
    }

    pub fn foreground() -> Option<Target> {
        // The call takes no pointers and returns null when no window is active.
        let window = unsafe { GetForegroundWindow() };
        (!window.is_null()).then_some(Target(window as isize))
    }

    pub fn left_button_down() -> bool {
        (unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) } as u16) & 0x8000 != 0
    }

    /// Finds the text cursor of the app in use, or the mouse when the app does not report one.
    pub fn place(target: Option<Target>) -> Place {
        let mut point = POINT { x: 0, y: 0 };
        let mut found = false;
        if let Some(Target(window)) = target {
            let mut info: GUITHREADINFO = unsafe { mem::zeroed() };
            info.cbSize = mem::size_of::<GUITHREADINFO>() as u32;
            // Both structures live on this stack frame for the length of the calls.
            unsafe {
                let thread = GetWindowThreadProcessId(window as HWND, std::ptr::null_mut());
                if GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndCaret.is_null() {
                    point = POINT {
                        x: info.rcCaret.left,
                        y: info.rcCaret.bottom,
                    };
                    found = ClientToScreen(info.hwndCaret, &mut point) != 0;
                }
            }
        }
        if !found {
            found = unsafe { GetCursorPos(&mut point) } != 0;
        }
        if !found {
            return Place::default();
        }
        let mut monitor: MONITORINFO = unsafe { mem::zeroed() };
        monitor.cbSize = mem::size_of::<MONITORINFO>() as u32;
        let known = unsafe {
            GetMonitorInfoW(
                MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
        } != 0;
        let RECT {
            left,
            top,
            right,
            bottom,
        } = monitor.rcWork;
        Place {
            anchor: Some((point.x, point.y)),
            area: known.then_some([left, top, right, bottom]),
        }
    }

    pub fn system_scale() -> f32 {
        (unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }) as f32 / 96.0
    }

    fn held(key: u16) -> bool {
        (unsafe { GetAsyncKeyState(i32::from(key)) } as u16) & 0x8000 != 0
    }

    fn key(virtual_key: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: virtual_key,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub(crate) fn send(inputs: &[INPUT]) -> bool {
        // The slice stays valid for the call, and Windows copies it.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                mem::size_of::<INPUT>() as i32,
            )
        };
        sent as usize == inputs.len()
    }

    /// Start would open when Win is released if Windows saw no other key in between.
    pub(crate) fn keep_start_closed() {
        // 0xE8 is unassigned, so apps ignore it.
        send(&[key(0xE8, 0, 0), key(0xE8, 0, KEYEVENTF_KEYUP)]);
    }

    /// Brings a window forward when one of this app's windows is in front.
    pub fn leave_to(target: Target) {
        // Windows checks both handles, and a window that has closed is simply not shown.
        unsafe {
            let mut process = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            if process == GetCurrentProcessId() {
                SetForegroundWindow(target.0 as HWND);
            }
        }
    }

    fn return_to(target: Target) -> Result<()> {
        let window = target.0 as HWND;
        ensure!(
            unsafe { IsWindow(window) } != 0,
            "The app you were using has closed"
        );
        let deadline = Instant::now() + Duration::from_millis(900);
        loop {
            let ready = unsafe { GetForegroundWindow() } == window;
            if ready
                && ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
                    .into_iter()
                    .any(held)
            {
                // Controls restore their own focus just after the window comes forward.
                thread::sleep(Duration::from_millis(40));
                return Ok(());
            }
            if !ready {
                unsafe { SetForegroundWindow(window) };
            }
            ensure!(
                Instant::now() < deadline,
                "Could not return to the app you were using"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn paste(target: Target, _store: &Store) -> Result<()> {
        return_to(target)?;
        ensure!(
            send(&[
                key(VK_CONTROL, 0, 0),
                key(VK_V, 0, 0),
                key(VK_V, 0, KEYEVENTF_KEYUP),
                key(VK_CONTROL, 0, KEYEVENTF_KEYUP),
            ]),
            "Windows blocked the paste"
        );
        Ok(())
    }

    /// Types characters directly, so the clipboard keeps what it held.
    pub fn type_text(target: Target, text: &str) -> Result<()> {
        return_to(target)?;
        let inputs: Vec<_> = text
            .encode_utf16()
            .flat_map(|unit| {
                [
                    key(0, unit, KEYEVENTF_UNICODE),
                    key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                ]
            })
            .collect();
        ensure!(send(&inputs), "Windows blocked the text");
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, ensure};
    use ashpd::desktop::{
        PersistMode,
        remote_desktop::{DeviceType, KeyState, RemoteDesktop},
    };
    use x11rb::{
        connection::Connection as _,
        protocol::{
            xproto::{
                AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, KEY_PRESS_EVENT,
                KEY_RELEASE_EVENT, KeyButMask, Window,
            },
            xtest::ConnectionExt as _,
        },
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };

    use super::*;

    const CONTROL: u32 = 0xffe3;
    const SHIFT: u32 = 0xffe1;
    const LETTER_V: u32 = 0x76;

    /// Terminals use Ctrl+Shift+V.
    const TERMINALS: &[&str] = &[
        "alacritty",
        "blackbox",
        "cool-retro-term",
        "deepin-terminal",
        "foot",
        "ghostty",
        "gnome-terminal",
        "guake",
        "kgx",
        "kitty",
        "konsole",
        "lxterminal",
        "mate-terminal",
        "ptyxis",
        "qterminal",
        "terminator",
        "terminology",
        "tilix",
        "wezterm",
        "xfce4-terminal",
        "yakuake",
    ];

    pub fn on_wayland() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
    }

    /// Wayland desktops ask before an app may press keys.
    pub fn needs_permission() -> bool {
        on_wayland()
    }

    pub(crate) struct Display {
        pub connection: RustConnection,
        pub root: Window,
        screen: usize,
    }

    impl Display {
        pub fn open() -> Result<Self> {
            let (connection, screen) = x11rb::connect(None).context("Could not reach X11")?;
            let root = connection.setup().roots[screen].root;
            Ok(Self {
                connection,
                root,
                screen,
            })
        }

        pub fn atom(&self, name: &str) -> Result<u32> {
            Ok(self
                .connection
                .intern_atom(false, name.as_bytes())?
                .reply()?
                .atom)
        }

        fn numbers(&self, window: Window, name: &str) -> Result<Vec<u32>> {
            let reply = self
                .connection
                .get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 64)?
                .reply()?;
            Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
        }

        pub fn active_window(&self) -> Option<Target> {
            self.numbers(self.root, "_NET_ACTIVE_WINDOW")
                .ok()?
                .first()
                .filter(|&&window| window != 0)
                .map(|&window| Target(window as isize))
        }

        /// The modifier keys that are down, as far as X11 sees them.
        pub fn modifiers(&self) -> u16 {
            let keys =
                KeyButMask::SHIFT | KeyButMask::CONTROL | KeyButMask::MOD1 | KeyButMask::MOD4;
            self.connection
                .query_pointer(self.root)
                .ok()
                .and_then(|request| request.reply().ok())
                .map_or(0, |pointer| u16::from(pointer.mask & keys))
        }

        fn work_area(&self) -> Option<[i32; 4]> {
            let desktop = self
                .numbers(self.root, "_NET_CURRENT_DESKTOP")
                .ok()
                .and_then(|values| values.first().copied())
                .unwrap_or_default() as usize;
            let areas = self.numbers(self.root, "_NET_WORKAREA").ok()?;
            let area = areas.as_chunks::<4>().0;
            let &[left, top, width, height] = area.get(desktop).or(area.first())?;
            Some([left, top, left + width, top + height].map(|value| value as i32))
        }

        pub fn place(&self, anchor: Option<(i32, i32)>) -> Place {
            let screen = &self.connection.setup().roots[self.screen];
            Place {
                anchor,
                area: self.work_area().or(Some([
                    0,
                    0,
                    i32::from(screen.width_in_pixels),
                    i32::from(screen.height_in_pixels),
                ])),
            }
        }

        pub fn keycode(&self, keysym: u32) -> Result<u8> {
            let setup = self.connection.setup();
            let count = setup.max_keycode - setup.min_keycode + 1;
            let map = self
                .connection
                .get_keyboard_mapping(setup.min_keycode, count)?
                .reply()?;
            let width = usize::from(map.keysyms_per_keycode).max(1);
            let index = map
                .keysyms
                .chunks(width)
                .position(|keys| keys.first() == Some(&keysym))
                .or_else(|| {
                    map.keysyms
                        .chunks(width)
                        .position(|keys| keys.contains(&keysym))
                })
                .context("This keyboard layout has no such key")?;
            Ok(setup.min_keycode + index as u8)
        }

        fn is_terminal(&self, window: Window) -> bool {
            self.connection
                .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 128)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| {
                    let class = String::from_utf8_lossy(&reply.value).to_lowercase();
                    class
                        .split('\0')
                        .any(|name| TERMINALS.iter().any(|terminal| name.contains(terminal)))
                })
        }

        fn return_to(&self, window: Window) -> Result<()> {
            let message = ClientMessageEvent::new(
                32,
                window,
                self.atom("_NET_ACTIVE_WINDOW")?,
                [2, x11rb::CURRENT_TIME, 0, 0, 0],
            );
            let modifiers =
                KeyButMask::CONTROL | KeyButMask::SHIFT | KeyButMask::MOD1 | KeyButMask::MOD4;
            let started = Instant::now();
            let mut asked = false;
            loop {
                let ready = self.active_window() == Some(Target(window as isize));
                let pointer = self.connection.query_pointer(self.root)?.reply()?;
                if ready && !pointer.mask.intersects(modifiers) {
                    thread::sleep(Duration::from_millis(40));
                    return Ok(());
                }
                // The window manager usually returns there by itself.
                if !ready && !asked && started.elapsed() > Duration::from_millis(150) {
                    asked = true;
                    self.connection.send_event(
                        false,
                        self.root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        message,
                    )?;
                    self.connection.flush()?;
                }
                ensure!(
                    started.elapsed() < Duration::from_millis(1200),
                    "Could not return to the app you were using"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn paste(&self, window: Window) -> Result<()> {
            self.return_to(window)?;
            let mut keys = vec![self.keycode(CONTROL)?];
            if self.is_terminal(window) {
                keys.push(self.keycode(SHIFT)?);
            }
            keys.push(self.keycode(LETTER_V)?);
            for (event, key) in keys
                .iter()
                .map(|&key| (KEY_PRESS_EVENT, key))
                .chain(keys.iter().rev().map(|&key| (KEY_RELEASE_EVENT, key)))
            {
                self.connection.xtest_fake_input(
                    event,
                    key,
                    x11rb::CURRENT_TIME,
                    x11rb::NONE,
                    0,
                    0,
                    0,
                )?;
            }
            self.connection.sync()?;
            Ok(())
        }
    }

    pub fn paste(target: Target, store: &Store) -> Result<()> {
        if on_wayland() {
            // The desktop returns to the last window as the panel closes.
            thread::sleep(Duration::from_millis(180));
            return pollster::block_on(press_through_portal(store, true));
        }
        Display::open()?.paste(target.0 as Window)
    }

    /// Asks the desktop for permission now, so the question does not interrupt a paste.
    pub fn request_permission(store: &Store) -> Result<()> {
        pollster::block_on(press_through_portal(store, false))
    }

    async fn press_through_portal(store: &Store, press: bool) -> Result<()> {
        let grant = store.paste_grant()?;
        ensure!(
            grant.is_some() || !press,
            "Allow pasting in Settings → Quick panel first"
        );
        let portal = RemoteDesktop::new().await?;
        let session = portal.create_session().await?;
        let result = async {
            portal
                .select_devices(
                    &session,
                    DeviceType::Keyboard.into(),
                    grant.as_deref(),
                    PersistMode::ExplicitlyRevoked,
                )
                .await?
                .response()?;
            let started = portal.start(&session, None).await?.response()?;
            // Each token works once and comes with its successor.
            store.save_paste_grant(started.restore_token())?;
            if press {
                for (key, state) in [
                    (CONTROL, KeyState::Pressed),
                    (LETTER_V, KeyState::Pressed),
                    (LETTER_V, KeyState::Released),
                    (CONTROL, KeyState::Released),
                ] {
                    portal
                        .notify_keyboard_keysym(&session, key as i32, state)
                        .await?;
                }
            }
            anyhow::Ok(())
        }
        .await;
        let _ = session.close().await;
        result
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn needs_permission() -> bool {
        true
    }

    pub fn paste(_target: Target, _store: &Store) -> Result<()> {
        anyhow::bail!("Paste with ⌘V")
    }
}
