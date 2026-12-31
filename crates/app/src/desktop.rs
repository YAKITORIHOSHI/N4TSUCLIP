use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use anyhow::{Context, Result};
use eframe::egui;

pub const APP_NAME: &str = "N4TSUCLIP";
pub const APP_ID: &str = "com.natsuki.n4tsuclip";
#[cfg(target_os = "linux")]
pub const PACKAGED_EXECUTABLE: &str = "/usr/bin/n4tsuclip";
/// `n4tsuclip --panel` leaves this file for the running app.
pub const PANEL_REQUEST: &str = "panel-request";
const APP_ICON: &[u8] = include_bytes!("../assets/n4tsuclip.png");

pub enum DesktopEvent {
    Feedback(String, bool),
    Lan(n4tsuclip_core::Event),
    Online(Result<n4tsuclip_core::OnlineReply>),
    DraftImage {
        peer: uuid::Uuid,
        image: Option<(n4tsuclip_core::Item, egui::TextureHandle)>,
    },
    DraftFile {
        peer: uuid::Uuid,
        file: n4tsuclip_core::Item,
        texture: Option<egui::TextureHandle>,
    },
    Thumbnail(i64, Option<egui::TextureHandle>),
    BackupFinished(Result<Option<std::path::PathBuf>>),
    TextPreview {
        row: i64,
        result: Result<String>,
    },
    Document {
        row: i64,
        result: Result<String>,
    },
    #[cfg(target_os = "windows")]
    NetworkProfiles(String),
    /// The panel shortcut was pressed.
    Panel(crate::hotkey::PanelRequest),
    SettingsChanged,
    /// A new copy was recorded.
    Captured,
    #[cfg(target_os = "linux")]
    PastePermission(Result<()>),
    Open,
    ToggleSync,
    /// Pauses clipboard sync for some minutes.
    PauseSync(i64),
    /// A timed pause ended.
    SyncResumed,
    Quit,
}

pub fn signal(sender: &mpsc::Sender<DesktopEvent>, ctx: &egui::Context, event: DesktopEvent) {
    if sender.send(event).is_ok() {
        // While the quick panel draws, a plain request would only wake the panel.
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

pub fn start_file_picker(
    ctx: &egui::Context,
    dialog: rfd::FileDialog,
    select: impl FnOnce(rfd::FileDialog) -> Option<PathBuf> + Send + 'static,
    finished: impl FnOnce(Option<PathBuf>) + Send + 'static,
) -> std::io::Result<mpsc::Receiver<()>> {
    let (picker, closed) = mpsc::channel();
    let repaint = ctx.clone();
    thread::Builder::new()
        .name("n4tsuclip-file-picker".into())
        .spawn(move || {
            let path = select(dialog);
            drop(picker);
            repaint.request_repaint_of(egui::ViewportId::ROOT);
            finished(path);
        })?;
    Ok(closed)
}

#[cfg(test)]
mod file_picker_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn file_picker_releases_the_window_on_selection_or_cancellation() {
        let ctx = egui::Context::default();
        let timeout = Duration::from_secs(2);
        for selection in [Some(PathBuf::from("attachment.png")), None] {
            let (select, wait_for_selection) = mpsc::channel();
            let (finish, finished) = mpsc::channel();
            let closed = start_file_picker(
                &ctx,
                rfd::FileDialog::new(),
                move |_| wait_for_selection.recv_timeout(timeout).unwrap(),
                move |path| finish.send(path).unwrap(),
            )
            .unwrap();
            assert_eq!(closed.try_recv(), Err(mpsc::TryRecvError::Empty));
            select.send(selection.clone()).unwrap();
            assert_eq!(finished.recv_timeout(timeout).unwrap(), selection);
            assert_eq!(closed.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
    }
}

#[cfg(target_os = "windows")]
pub fn read_network_profiles(sender: mpsc::Sender<DesktopEvent>, ctx: egui::Context) {
    use std::{
        collections::BTreeSet, os::windows::process::CommandExt, path::PathBuf, process::Command,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    thread::spawn(move || {
        let profiles = std::env::var_os("SystemRoot")
            .and_then(|root| {
                Command::new(
                    PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe"),
                )
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "Get-NetConnectionProfile | Select-Object -ExpandProperty NetworkCategory",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()
            })
            .filter(|output| output.status.success())
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|value| matches!(*value, "Public" | "Private" | "DomainAuthenticated"))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Unavailable".into());
        signal(&sender, &ctx, DesktopEvent::NetworkProfiles(profiles));
    });
}

pub fn instance_lock(directory: &Path, background: bool, panel: bool) -> Result<Option<File>> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .context("Create application data directory")?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("instance.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => {
            if panel {
                fs::write(directory.join(PANEL_REQUEST), b"panel")?;
            } else if !background {
                fs::write(directory.join("show-request"), b"show")?;
            }
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn auto_launch(extra_args: &[String]) -> Result<auto_launch::AutoLaunch> {
    let executable = std::env::current_exe()?;
    let mut args = vec!["--background"];
    args.extend(extra_args.iter().map(String::as_str));
    let mut builder = auto_launch::AutoLaunchBuilder::new();
    builder
        .set_app_name(APP_NAME)
        .set_app_path(
            executable
                .to_str()
                .context("Executable path is not Unicode")?,
        )
        .set_args(&args);
    #[cfg(target_os = "macos")]
    builder.set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent);
    Ok(builder.build()?)
}

#[cfg(target_os = "linux")]
pub fn auto_launch(extra_args: &[String]) -> Result<autostart::Entry> {
    autostart::Entry::new(extra_args)
}

#[cfg(target_os = "linux")]
pub fn register_launcher() -> Result<()> {
    let directories = directories::BaseDirs::new().context("Locate the XDG data directory")?;
    let data = directories.data_dir();
    let launcher = data.join("applications").join(format!("{APP_ID}.desktop"));
    let executable = std::env::current_exe()?;
    let packaged = executable == Path::new(PACKAGED_EXECUTABLE);
    const MANAGED: &str = "X-N4TSUCLIP-Managed=true";
    match fs::read_to_string(&launcher) {
        Ok(existing) if !existing.lines().any(|line| line == MANAGED) => return Ok(()),
        // The old per-user launcher would hide the package's system launcher.
        Ok(_) if packaged => {
            return fs::remove_file(&launcher).context("Remove the portable launcher");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if packaged {
        return Ok(());
    }

    let icon = data
        .join("icons/hicolor/64x64/apps")
        .join(format!("{APP_ID}.png"));
    let icon_path = icon
        .to_str()
        .context("Icon path is not Unicode")?
        .replace('\\', r"\\")
        .replace('\n', r"\n")
        .replace('\r', r"\r");
    let command = autostart::quote_argument(
        executable
            .to_str()
            .context("Executable path is not Unicode")?,
    );
    let content = format!(
        "[Desktop Entry]\nType=Application\nName={APP_NAME}\nExec={command}\nIcon={icon_path}\nStartupWMClass={APP_ID}\nTerminal=false\nCategories=Utility;\n{MANAGED}\n"
    );
    write_launcher_file(&icon, APP_ICON)?;
    write_launcher_file(&launcher, content.as_bytes())
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn write_launcher_file(path: &Path, content: &[u8]) -> Result<()> {
    use std::io::Write as _;

    if fs::read(path).is_ok_and(|saved| saved == content) {
        return Ok(());
    }
    let parent = path.parent().context("Locate the launcher directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(content)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(target_os = "linux")]
mod autostart {
    use std::{
        io::{ErrorKind, Write},
        path::PathBuf,
    };

    use super::*;

    pub struct Entry {
        path: PathBuf,
        exec: String,
    }

    impl Entry {
        pub fn new(extra_args: &[String]) -> Result<Self> {
            let directories =
                directories::BaseDirs::new().context("Locate the XDG config directory")?;
            let executable = std::env::current_exe()?;
            let executable = executable
                .to_str()
                .context("Executable path is not Unicode")?;
            let exec = [executable, "--background"]
                .into_iter()
                .chain(extra_args.iter().map(String::as_str))
                .map(quote_argument)
                .collect::<Vec<_>>()
                .join(" ");
            let path = directories
                .config_dir()
                .join("autostart")
                .join("N4TSUCLIP.desktop");
            Ok(Self { path, exec })
        }

        pub fn is_enabled(&self) -> Result<bool> {
            match fs::read_to_string(&self.path) {
                Ok(content) => Ok(!content.lines().any(|line| {
                    matches!(
                        line.trim(),
                        "Hidden=true" | "X-GNOME-Autostart-enabled=false"
                    )
                })),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error.into()),
            }
        }

        pub fn enable(&self) -> Result<()> {
            let directory = self
                .path
                .parent()
                .context("Locate the XDG autostart directory")?;
            fs::create_dir_all(directory)?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            writeln!(
                file,
                "[Desktop Entry]\nType=Application\nName=N4TSUCLIP\nExec={}\nTerminal=false\nStartupNotify=false",
                self.exec
            )?;
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            Ok(())
        }

        pub fn disable(&self) -> Result<()> {
            match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        }
    }

    pub(super) fn quote_argument(argument: &str) -> String {
        let mut quoted = String::from("\"");
        for ch in argument.chars() {
            match ch {
                '\\' => quoted.push_str(r"\\\\"),
                '"' | '\x60' | '$' => {
                    quoted.push_str(r"\\");
                    quoted.push(ch);
                }
                '%' => quoted.push_str("%%"),
                '\n' => quoted.push_str(r"\n"),
                '\r' => quoted.push_str(r"\r"),
                '\t' => quoted.push_str(r"\t"),
                _ => quoted.push(ch),
            }
        }
        quoted.push('"');
        quoted
    }
}

pub struct Notifier(mpsc::SyncSender<(&'static str, String)>);

impl Notifier {
    pub fn new(_events: &mpsc::Sender<DesktopEvent>, _ctx: &egui::Context) -> Self {
        let (send, receive) = mpsc::sync_channel::<(&'static str, String)>(8);
        #[cfg(target_os = "windows")]
        let (events, ctx) = (_events.clone(), _ctx.clone());
        thread::spawn(move || {
            #[cfg(target_os = "windows")]
            let icon = match register_notification_icon() {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("N4TSUCLIP notification registration · {error:#}");
                    return;
                }
            };
            for (summary, body) in receive {
                #[cfg(target_os = "windows")]
                let result = {
                    let events = events.clone();
                    let ctx = ctx.clone();
                    tauri_winrt_notification::Toast::new(APP_ID)
                        .title(summary)
                        .text1(&body)
                        .icon(&icon, tauri_winrt_notification::IconCrop::Square, APP_NAME)
                        .add_button("Open N4TSUCLIP", "open")
                        .on_activated(move |_| {
                            signal(&events, &ctx, DesktopEvent::Open);
                            Ok(())
                        })
                        .show()
                };
                #[cfg(not(target_os = "windows"))]
                let result = {
                    let mut notification = notify_rust::Notification::new();
                    notification.appname(APP_NAME).summary(summary).body(&body);
                    #[cfg(target_os = "linux")]
                    notification.icon("edit-paste");
                    notification.show()
                };
                if let Err(error) = result {
                    eprintln!("N4TSUCLIP notification · {error}");
                }
            }
        });
        Self(send)
    }

    pub fn show(&self, summary: &'static str, body: String) {
        let _ = self.0.try_send((summary, body));
    }
}

#[cfg(target_os = "windows")]
fn register_notification_icon() -> Result<std::path::PathBuf> {
    let directories = directories::BaseDirs::new().context("Locate local app data")?;
    let directory = directories.data_local_dir().join(APP_NAME);
    let ico = directory.join("notification.ico");
    let png = directory.join("notification.png");
    write_launcher_file(
        &ico,
        include_bytes!("../../../packaging/windows/n4tsuclip.ico"),
    )?;
    write_launcher_file(&png, APP_ICON)?;
    let app_id = windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
    app_id.set_string("DisplayName", APP_NAME)?;
    app_id.set_string("IconUri", ico.to_str().context("Icon path is not Unicode")?)?;
    Ok(png)
}

pub fn icon_pixels() -> Vec<u8> {
    n4tsuclip_core::decode_png(APP_ICON)
        .expect("embedded N4TSUCLIP icon")
        .into_rgba8()
        .into_raw()
}

#[cfg(target_os = "linux")]
mod tray {
    use ksni::blocking::TrayMethods;

    use super::*;

    pub struct Tray(ksni::blocking::Handle<Menu>);

    struct Menu {
        sender: mpsc::Sender<DesktopEvent>,
        ctx: egui::Context,
        syncing: bool,
    }

    impl ksni::Tray for Menu {
        fn id(&self) -> String {
            APP_ID.into()
        }
        fn title(&self) -> String {
            APP_NAME.into()
        }

        fn activate(&mut self, _: i32, _: i32) {
            signal(&self.sender, &self.ctx, DesktopEvent::Open);
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let mut pixels = icon_pixels();
            for color in pixels.as_chunks_mut::<4>().0 {
                color.rotate_right(1);
            }
            vec![ksni::Icon {
                width: 64,
                height: 64,
                data: pixels,
            }]
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::{MenuItem, StandardItem};
            let pause = |(_, label, minutes): (&str, &str, i64)| {
                StandardItem {
                    label: label.into(),
                    enabled: self.syncing,
                    activate: Box::new(move |menu: &mut Self| {
                        signal(&menu.sender, &menu.ctx, DesktopEvent::PauseSync(minutes))
                    }),
                    ..Default::default()
                }
                .into()
            };
            vec![
                StandardItem {
                    label: "Open N4TSUCLIP".into(),
                    activate: Box::new(|menu: &mut Self| {
                        signal(&menu.sender, &menu.ctx, DesktopEvent::Open)
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: sync_label(self.syncing).into(),
                    activate: Box::new(|menu: &mut Self| {
                        signal(&menu.sender, &menu.ctx, DesktopEvent::ToggleSync)
                    }),
                    ..Default::default()
                }
                .into(),
                pause(PAUSES[0]),
                pause(PAUSES[1]),
                MenuItem::Separator,
                StandardItem {
                    label: "Quit".into(),
                    activate: Box::new(|menu: &mut Self| {
                        signal(&menu.sender, &menu.ctx, DesktopEvent::Quit)
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    impl Tray {
        pub fn new(
            sender: mpsc::Sender<DesktopEvent>,
            ctx: egui::Context,
            syncing: bool,
        ) -> Result<Self> {
            Ok(Self(
                Menu {
                    sender,
                    ctx,
                    syncing,
                }
                .spawn()?,
            ))
        }

        pub fn update_sync(&self, syncing: bool) {
            self.0.update(|menu| menu.syncing = syncing);
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod tray {
    use tray_icon::{
        Icon, TrayIcon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    #[cfg(target_os = "windows")]
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    use super::*;

    pub struct Tray {
        _icon: TrayIcon,
        toggle: MenuItem,
        pauses: [MenuItem; 2],
    }

    impl Tray {
        pub fn new(
            sender: mpsc::Sender<DesktopEvent>,
            ctx: egui::Context,
            syncing: bool,
        ) -> Result<Self> {
            let menu = Menu::new();
            let open = MenuItem::with_id("open", "Open N4TSUCLIP", true, None);
            let toggle = MenuItem::with_id("sync", sync_label(syncing), true, None);
            let pauses = PAUSES.map(|(id, label, _)| MenuItem::with_id(id, label, syncing, None));
            let quit = MenuItem::with_id("quit", "Quit", true, None);
            menu.append_items(&[
                &open,
                &toggle,
                &pauses[0],
                &pauses[1],
                &PredefinedMenuItem::separator(),
                &quit,
            ])?;
            let builder = TrayIconBuilder::new()
                .with_tooltip(APP_NAME)
                .with_menu(Box::new(menu))
                .with_icon(Icon::from_rgba(icon_pixels(), 64, 64)?);
            #[cfg(target_os = "windows")]
            let builder = {
                let sender = sender.clone();
                let ctx = ctx.clone();
                TrayIconEvent::set_event_handler(Some(move |event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        signal(&sender, &ctx, DesktopEvent::Open);
                    }
                }));
                builder.with_menu_on_left_click(false)
            };
            let icon = builder.build()?;
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                let event = match event.id.0.as_str() {
                    "open" => DesktopEvent::Open,
                    "sync" => DesktopEvent::ToggleSync,
                    "quit" => DesktopEvent::Quit,
                    id => match PAUSES.iter().find(|pause| pause.0 == id) {
                        Some((_, _, minutes)) => DesktopEvent::PauseSync(*minutes),
                        None => return,
                    },
                };
                signal(&sender, &ctx, event);
            })));
            Ok(Self {
                _icon: icon,
                toggle,
                pauses,
            })
        }

        pub fn update_sync(&self, syncing: bool) {
            self.toggle.set_text(sync_label(syncing));
            for pause in &self.pauses {
                pause.set_enabled(syncing);
            }
        }
    }
}

/// Timed pauses in the tray menu: an ID, a label, and minutes.
const PAUSES: [(&str, &str, i64); 2] = [
    ("pause-15", "Pause for 15 minutes", 15),
    ("pause-60", "Pause for 1 hour", 60),
];

fn sync_label(syncing: bool) -> &'static str {
    if syncing {
        "Pause clipboard sync"
    } else {
        "Resume clipboard sync"
    }
}

pub use tray::Tray;
