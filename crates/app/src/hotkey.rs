//! Listens for the quick panel shortcut while the app runs.
//!
//! Windows reserves Win+V, so a keyboard hook takes that one combination and passes every other
//! key on. Windows gets it back when the hook goes away with the app. X11 desktops use a key
//! grab, and Wayland desktops bind the shortcut through their settings portal.

use std::sync::{Arc, Mutex, mpsc};

use eframe::egui;

use crate::{
    desktop::{DesktopEvent, signal},
    paste::{Place, Target},
};

pub const SHORTCUT: &str = if cfg!(target_os = "windows") {
    "Win+V"
} else {
    "Super+Z"
};

#[derive(Clone, Debug, Default)]
pub struct PanelRequest {
    pub target: Option<Target>,
    pub place: Place,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The desktop may be asking the user.
    Waiting,
    #[cfg_attr(target_os = "macos", expect(dead_code))]
    Ready(String),
    /// The user said no when the desktop asked.
    Declined,
    Unavailable(String),
}

#[derive(Clone)]
struct Reporter {
    status: Arc<Mutex<Status>>,
    #[cfg_attr(target_os = "macos", expect(dead_code))]
    events: mpsc::Sender<DesktopEvent>,
    ctx: egui::Context,
}

impl Reporter {
    fn set(&self, status: Status) {
        *self.status.lock().expect("shortcut status") = status;
        self.ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    #[cfg_attr(target_os = "macos", expect(dead_code))]
    fn pressed(&self, request: PanelRequest) {
        signal(&self.events, &self.ctx, DesktopEvent::Panel(request));
    }
}

/// Dropping this releases the shortcut.
pub struct Hotkey {
    status: Arc<Mutex<Status>>,
    _listener: Option<platform::Listener>,
}

impl Hotkey {
    pub fn start(events: mpsc::Sender<DesktopEvent>, ctx: egui::Context) -> Self {
        let status = Arc::new(Mutex::new(Status::Waiting));
        let reporter = Reporter {
            status: Arc::clone(&status),
            events,
            ctx,
        };
        let listener = match platform::Listener::start(reporter.clone()) {
            Ok(listener) => Some(listener),
            Err(error) => {
                reporter.set(Status::Unavailable(format!("{error:#}")));
                None
            }
        };
        Self {
            status,
            _listener: listener,
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().expect("shortcut status").clone()
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    use anyhow::{Context as _, Result};
    use windows_sys::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            Input::{
                KeyboardAndMouse::{
                    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
                },
                RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW,
                SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT,
                WM_SYSKEYDOWN,
            },
        },
    };

    use super::{PanelRequest, Reporter, SHORTCUT, Status};
    use crate::paste;

    /// The hook callback takes no context argument, so its channel lives here.
    static PRESSED: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
    static HOLDING: AtomicBool = AtomicBool::new(false);

    pub struct Listener {
        thread: u32,
        join: Option<thread::JoinHandle<()>>,
    }

    impl Listener {
        pub fn start(reporter: Reporter) -> Result<Self> {
            // The hook must return at once, so another thread looks up the window in use.
            let (sender, presses) = mpsc::channel();
            *PRESSED.lock().expect("shortcut channel") = Some(sender);
            let pressed = reporter.clone();
            thread::Builder::new()
                .name("n4tsuclip-panel-request".into())
                .spawn(move || {
                    while presses.recv().is_ok() {
                        paste::keep_start_closed();
                        let target = paste::foreground();
                        pressed.pressed(PanelRequest {
                            target,
                            place: paste::place(target),
                        });
                    }
                })?;
            let (started, thread_id) = mpsc::channel();
            let join = thread::Builder::new()
                .name("n4tsuclip-shortcut".into())
                .spawn(move || {
                    stop_raw_keyboard_input();
                    // The callback is a static function and this thread runs its message loop.
                    let hook = unsafe {
                        SetWindowsHookExW(
                            WH_KEYBOARD_LL,
                            Some(on_key),
                            GetModuleHandleW(std::ptr::null()),
                            0,
                        )
                    };
                    if hook.is_null() {
                        let error = std::io::Error::last_os_error();
                        reporter.set(Status::Unavailable(format!(
                            "Windows refused the {SHORTCUT} shortcut · {error}"
                        )));
                        return;
                    }
                    let _ = started.send(unsafe { GetCurrentThreadId() });
                    reporter.set(Status::Ready(SHORTCUT.into()));
                    let mut message: MSG = unsafe { std::mem::zeroed() };
                    while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {}
                    unsafe { UnhookWindowsHookEx(hook) };
                })?;
            let thread = thread_id.recv().context("Windows refused the shortcut")?;
            Ok(Self {
                thread,
                join: Some(join),
            })
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
            *PRESSED.lock().expect("shortcut channel") = None;
            HOLDING.store(false, Ordering::Relaxed);
        }
    }

    /// Windows skips the app's own hook while one of its windows is in front and reads raw key
    /// input. winit asks for that input and egui does not use it.
    fn stop_raw_keyboard_input() {
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        };
        // Removing it can only fail when nothing asked for it.
        unsafe { RegisterRawInputDevices(&keyboard, 1, size_of::<RAWINPUTDEVICE>() as u32) };
    }

    fn down(key: u16) -> bool {
        (unsafe { GetAsyncKeyState(i32::from(key)) } as u16) & 0x8000 != 0
    }

    unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // Windows passes a valid KBDLLHOOKSTRUCT for this code.
            let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
            if key.vkCode == u32::from(VK_V) {
                if matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    let shortcut = (down(VK_LWIN) || down(VK_RWIN))
                        && ![VK_CONTROL, VK_SHIFT, VK_MENU].into_iter().any(down);
                    if HOLDING.load(Ordering::Relaxed) {
                        return 1;
                    }
                    if shortcut
                        && let Ok(channel) = PRESSED.try_lock()
                        && channel
                            .as_ref()
                            .is_some_and(|channel| channel.send(()).is_ok())
                    {
                        HOLDING.store(true, Ordering::Relaxed);
                        return 1;
                    }
                } else if HOLDING.swap(false, Ordering::Relaxed) {
                    return 1;
                }
            }
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, message, data) }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, Result, bail};
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    use futures_channel::oneshot;
    use futures_util::{
        StreamExt as _,
        future::{self, Either},
        stream::select,
    };
    use x11rb::{
        connection::Connection as _,
        protocol::{
            Event,
            xproto::{
                ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, CreateWindowAux,
                EventMask, GrabMode, ModMask, Window, WindowClass,
            },
        },
    };

    use super::{PanelRequest, Reporter, SHORTCUT, Status};
    use crate::{
        desktop::APP_ID,
        paste::{Display, on_wayland},
    };

    const LETTER_Z: u32 = 0x7a;
    const SHORTCUT_ID: &str = "quick-panel";
    /// A held shortcut starts to repeat within this time on the usual desktop settings.
    const REPEATS_WITHIN: Duration = Duration::from_millis(600);
    /// The letter comes up just after its modifier when both are let go together.
    const LETTER_FOLLOWS: Duration = Duration::from_millis(80);

    #[derive(Clone, Copy)]
    pub enum Keys {
        Pressed,
        Released,
    }

    pub enum Listener {
        X11 {
            display: Arc<Display>,
            window: Window,
            stopping: Arc<AtomicBool>,
        },
        Portal(Option<oneshot::Sender<()>>),
    }

    impl Listener {
        pub fn start(reporter: Reporter) -> Result<Self> {
            if on_wayland() {
                let (stop, stopped) = oneshot::channel();
                thread::Builder::new()
                    .name("n4tsuclip-shortcut".into())
                    .spawn(move || {
                        if let Err(error) = pollster::block_on(portal(&reporter, stopped)) {
                            reporter.set(portal_problem(&error));
                        }
                    })?;
                return Ok(Self::Portal(Some(stop)));
            }
            Self::grab(reporter)
        }

        fn grab(reporter: Reporter) -> Result<Self> {
            let display = Arc::new(Display::open()?);
            grab_keys(&display, display.root)?;
            // This window never shows. It receives the message that ends the thread.
            let window = display.connection.generate_id()?;
            display
                .connection
                .create_window(
                    0,
                    window,
                    display.root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    x11rb::COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )?
                .check()?;
            let stopping = Arc::new(AtomicBool::new(false));
            let (watched, stop) = (Arc::clone(&display), Arc::clone(&stopping));
            thread::Builder::new()
                .name("n4tsuclip-shortcut".into())
                .spawn(move || {
                    reporter.set(Status::Ready(SHORTCUT.into()));
                    if let Err(error) = watch(&watched, &stop, &reporter)
                        && !stop.load(Ordering::Relaxed)
                    {
                        reporter.set(Status::Unavailable(format!("{error:#}")));
                    }
                })?;
            Ok(Self::X11 {
                display,
                window,
                stopping,
            })
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            match self {
                Self::X11 {
                    display,
                    window,
                    stopping,
                } => {
                    stopping.store(true, Ordering::Relaxed);
                    let connection = &display.connection;
                    let _ = connection.send_event(
                        false,
                        *window,
                        EventMask::NO_EVENT,
                        ClientMessageEvent::new(8, *window, 1u32, [0u8; 20]),
                    );
                    let _ = connection.flush();
                }
                Self::Portal(stop) => {
                    if let Some(stop) = stop.take() {
                        let _ = stop.send(());
                    }
                }
            }
        }
    }

    fn grab_keys(display: &Display, window: Window) -> Result<()> {
        let key = display.keycode(LETTER_Z)?;
        // Caps Lock and Num Lock count as modifiers, so each combination needs its own grab.
        for locks in [
            ModMask::default(),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ] {
            display
                .connection
                .grab_key(
                    false,
                    window,
                    ModMask::M4 | locks,
                    key,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .check()
                .ok()
                .with_context(|| format!("Another app already uses {SHORTCUT}"))?;
        }
        Ok(())
    }

    /// Cinnamon holds the Super key for its menu and replays what follows to the window in use.
    /// Replayed keys skip grabs on the root window, so that window needs a grab as well.
    fn follow_window(display: &Display, grabbed: &mut Option<Window>) {
        let active = display.active_window().map(|target| target.0 as Window);
        if active == *grabbed {
            return;
        }
        // The old window may be gone, and another app may own the grab on the new one.
        if let Some(window) = grabbed.take() {
            let _ = display
                .connection
                .ungrab_key(0u8, window, ModMask::ANY)
                .map(|request| request.check());
        }
        if let Some(window) = active {
            let _ = grab_keys(display, window);
        }
        *grabbed = active;
    }

    fn watch(display: &Display, stopping: &AtomicBool, reporter: &Reporter) -> Result<()> {
        display
            .connection
            .change_window_attributes(
                display.root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        let active = display.atom("_NET_ACTIVE_WINDOW")?;
        let mut grabbed = None;
        follow_window(display, &mut grabbed);
        let mut held = None;
        let mut released = false;
        loop {
            let event = match held {
                None => display.connection.wait_for_event()?,
                Some(key) => match display.connection.poll_for_event()? {
                    Some(event) => event,
                    // The last repeats of a held key can wait behind the news that it is up.
                    None if released => {
                        (held, released) = (None, false);
                        continue;
                    }
                    None => {
                        // The release goes missing when the panel closes under the held key.
                        thread::sleep(Duration::from_millis(12));
                        let keys = display.connection.query_keymap()?.reply()?.keys;
                        released = keys[usize::from(key / 8)] & (1u8 << (key % 8)) == 0;
                        continue;
                    }
                },
            };
            if stopping.load(Ordering::Relaxed) {
                for window in grabbed.into_iter().chain([display.root]) {
                    let _ = display
                        .connection
                        .ungrab_key(0u8, window, ModMask::ANY)
                        .map(|request| request.check());
                }
                return Ok(());
            }
            match event {
                Event::KeyPress(press) => {
                    // A held key keeps sending presses.
                    let repeated = held.replace(press.detail).is_some();
                    if !repeated {
                        reporter.pressed(PanelRequest {
                            target: display.active_window(),
                            place: display.place(Some((press.root_x.into(), press.root_y.into()))),
                        });
                    }
                }
                Event::PropertyNotify(change) if change.atom == active => {
                    follow_window(display, &mut grabbed);
                }
                Event::MappingNotify(_) => {
                    for window in grabbed.take().into_iter().chain([display.root]) {
                        let _ = display
                            .connection
                            .ungrab_key(0u8, window, ModMask::ANY)
                            .map(|request| request.check());
                    }
                    grab_keys(display, display.root)?;
                    follow_window(display, &mut grabbed);
                }
                _ => {}
            }
        }
    }

    async fn portal(reporter: &Reporter, stopped: oneshot::Receiver<()>) -> Result<()> {
        // The desktop files the shortcut under this name. It must be the first portal request.
        let _ = ashpd::register_host_app(APP_ID.try_into()?).await;
        let portal = GlobalShortcuts::new().await?;
        let session = portal.create_session().await?;
        let pressed = portal.receive_activated().await?;
        let released = portal.receive_deactivated().await?;
        let mut keys = std::pin::pin!(select(
            pressed.map(|event| (event.shortcut_id() == SHORTCUT_ID, Keys::Pressed)),
            released.map(|event| (event.shortcut_id() == SHORTCUT_ID, Keys::Released)),
        ));
        let shortcut = NewShortcut::new(SHORTCUT_ID, "Open the N4TSUCLIP quick panel")
            .preferred_trigger("LOGO+z");
        let bound = portal
            .bind_shortcuts(&session, &[shortcut], None)
            .await?
            .response()?;
        let trigger = bound
            .shortcuts()
            .iter()
            .find(|shortcut| shortcut.id() == SHORTCUT_ID)
            .context("The shortcut was not added")?
            .trigger_description()
            .to_owned();
        reporter.set(Status::Ready(readable(&trigger)));
        let (sender, presses) = mpsc::channel();
        let opener = reporter.clone();
        thread::Builder::new()
            .name("n4tsuclip-panel-request".into())
            .spawn(move || {
                while let Ok(key) = presses.recv() {
                    if matches!(key, Keys::Pressed) {
                        let request = request();
                        wait_for_release(&presses, REPEATS_WITHIN);
                        opener.pressed(request);
                    }
                }
            })?;
        let mut stopped = stopped;
        loop {
            match future::select(keys.next(), stopped).await {
                Either::Left((Some((ours, key)), waiting)) => {
                    stopped = waiting;
                    if ours {
                        sender.send(key)?;
                    }
                }
                Either::Left((None, _)) => bail!("The desktop stopped sending shortcuts"),
                Either::Right(_) => {
                    let _ = session.close().await;
                    return Ok(());
                }
            }
        }
    }

    /// Waits until the shortcut is let go. GNOME keeps the release of its shortcuts to itself, so
    /// a window that gets the keyboard before then sees a letter that never comes up again.
    fn wait_for_release(keys: &mpsc::Receiver<Keys>, repeats_within: Duration) {
        let display = Display::open().ok();
        until_released(keys, repeats_within, || {
            display.as_ref().map_or(0, Display::modifiers)
        });
    }

    /// GNOME reports no release when the modifier comes up before the letter. X11 shows that
    /// modifier while an X11 window has the keyboard. Otherwise the repeats have to stop.
    pub fn until_released(
        keys: &mpsc::Receiver<Keys>,
        repeats_within: Duration,
        mut modifiers: impl FnMut() -> u16,
    ) {
        let mut seen = 0;
        let mut pressed = Instant::now();
        while pressed.elapsed() < repeats_within {
            let down = modifiers();
            if seen & !down != 0 {
                thread::sleep(LETTER_FOLLOWS);
                return;
            }
            seen |= down;
            match keys.recv_timeout(Duration::from_millis(10)) {
                Ok(Keys::Pressed) => pressed = Instant::now(),
                Ok(Keys::Released) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Opens the panel for a shortcut that the user made in the desktop's own settings.
    pub fn open_when_released(open: impl FnOnce(PanelRequest) + Send + 'static) {
        /// These shortcuts report nothing, so this covers a normal press.
        const NORMAL_PRESS: Duration = Duration::from_millis(250);

        let request = request();
        if !on_wayland() {
            return open(request);
        }
        thread::spawn(move || {
            let (_unused, keys) = mpsc::channel();
            wait_for_release(&keys, NORMAL_PRESS);
            open(request);
        });
    }

    /// GNOME describes a shortcut as “Press <Super>z”.
    pub fn readable(trigger: &str) -> String {
        let keys = trigger
            .trim_start_matches("Press ")
            .replace('<', "")
            .replace('>', "+");
        match keys.rsplit_once('+') {
            Some((modifiers, key)) => format!("{modifiers}+{}", key.to_uppercase()),
            None if keys.is_empty() => SHORTCUT.into(),
            None => keys,
        }
    }

    /// Wayland hides the window in use and the pointer, so the panel opens in the middle.
    pub fn request() -> PanelRequest {
        Display::open().map_or_else(
            |_| PanelRequest::default(),
            |display| PanelRequest {
                target: display.active_window(),
                place: display.place(None),
            },
        )
    }

    fn portal_problem(error: &anyhow::Error) -> Status {
        match error.downcast_ref() {
            Some(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                Status::Declined
            }
            _ => Status::Unavailable(format!(
                "This desktop does not let apps set {SHORTCUT}. Add a keyboard shortcut in its settings that runs “n4tsuclip --panel”."
            )),
        }
    }
}

/// Opens the panel for `n4tsuclip --panel` while the app runs.
pub fn open(events: mpsc::Sender<DesktopEvent>, ctx: egui::Context) {
    let open = move |request| signal(&events, &ctx, DesktopEvent::Panel(request));
    #[cfg(target_os = "linux")]
    platform::open_when_released(open);
    #[cfg(not(target_os = "linux"))]
    open(request());
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn shows_the_desktop_shortcut_in_plain_form() {
        for (trigger, shown) in [
            ("Press <Super>z", "Super+Z"),
            ("Press <Super><Shift>v", "Super+Shift+V"),
            ("Meta+Z", "Meta+Z"),
            ("", "Super+Z"),
        ] {
            assert_eq!(super::platform::readable(trigger), shown);
        }
    }

    #[test]
    fn waits_until_the_shortcut_is_let_go() {
        use super::platform::{Keys, until_released};
        use std::{
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };

        const SUPER: u16 = 1 << 6;
        let ms = Duration::from_millis;
        let waited = |events: &'static [(u64, Keys)], modifiers: fn(Duration) -> u16| {
            let (sender, keys) = mpsc::channel();
            let started = Instant::now();
            thread::spawn(move || {
                for &(at, key) in events {
                    thread::sleep(ms(at).saturating_sub(started.elapsed()));
                    let _ = sender.send(key);
                }
                thread::sleep(ms(2000));
            });
            until_released(&keys, ms(300), || modifiers(started.elapsed()));
            started.elapsed()
        };

        let tapped = waited(&[(60, Keys::Released)], |_| 0);
        assert!(tapped >= ms(60) && tapped < ms(280), "{tapped:?}");
        let held = waited(
            &[
                (200, Keys::Pressed),
                (400, Keys::Pressed),
                (600, Keys::Released),
            ],
            |_| SUPER,
        );
        assert!(held >= ms(600), "{held:?}");
        let modifier_first = waited(&[], |at| {
            if at < Duration::from_millis(50) {
                SUPER
            } else {
                0
            }
        });
        assert!(
            modifier_first >= ms(50) && modifier_first < ms(280),
            "{modifier_first:?}"
        );
        let unreported = waited(&[], |_| 0);
        assert!(unreported >= ms(300), "{unreported:?}");
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Reporter;

    pub struct Listener;

    impl Listener {
        pub fn start(_: Reporter) -> anyhow::Result<Self> {
            anyhow::bail!("macOS has no panel shortcut yet. Run “n4tsuclip --panel” to open it.")
        }
    }
}

/// The request that `n4tsuclip --panel` makes, where no key press gave a position.
pub fn request() -> PanelRequest {
    #[cfg(target_os = "windows")]
    {
        let target = crate::paste::foreground();
        PanelRequest {
            target,
            place: crate::paste::place(target),
        }
    }
    #[cfg(target_os = "linux")]
    {
        platform::request()
    }
    #[cfg(target_os = "macos")]
    {
        PanelRequest::default()
    }
}
