#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod clipboard;
mod dashboard;
mod desktop;
mod theme;
mod vault;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use directories::ProjectDirs;
use eframe::egui;
use n4tsuclip_core::{DEFAULT_PORT, Lan, Store};

use desktop::{APP_ID, APP_NAME};

#[derive(Clone)]
struct Options {
    directory: PathBuf,
    port: u16,
    background: bool,
    startup_args: Vec<String>,
}

impl Options {
    fn parse() -> Result<Option<Self>> {
        let project = ProjectDirs::from("com", "natsuki", APP_NAME)
            .context("Could not locate your application data directory")?;
        let mut directory = project.data_local_dir().to_path_buf();
        let mut port = DEFAULT_PORT;
        let mut background = false;
        let mut startup_args = Vec::new();
        let mut args = std::env::args_os().skip(1);
        while let Some(argument) = args.next() {
            match argument.to_str() {
                Some("--background") => background = true,
                Some("--data-dir") => {
                    directory = PathBuf::from(args.next().context("--data-dir requires a path")?);
                    directory = std::path::absolute(&directory)?;
                    startup_args.extend([
                        "--data-dir".into(),
                        directory.to_string_lossy().into_owned(),
                    ]);
                }
                Some("--port") => {
                    let value = args.next().context("--port requires a number")?;
                    port = value.to_str().context("Invalid port")?.parse()?;
                    ensure!(port != 0, "Choose a port between 1 and 65535");
                    startup_args.extend(["--port".into(), port.to_string()]);
                }
                Some("--help" | "-h") => {
                    println!(
                        "N4TSUCLIP\n\nUsage: n4tsuclip [--background] [--port PORT] [--data-dir DIRECTORY]"
                    );
                    return Ok(None);
                }
                _ => bail!("Unknown argument {}", argument.to_string_lossy()),
            }
        }
        Ok(Some(Self {
            directory,
            port,
            background,
            startup_args,
        }))
    }
}

fn main() {
    if let Err(error) = run() {
        let description = format!("{error:#}");
        eprintln!("{APP_NAME} · {description}");
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        rfd::MessageDialog::new()
            .set_title(APP_NAME)
            .set_description(description)
            .set_level(rfd::MessageLevel::Error)
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Some(options) = Options::parse()? else {
        return Ok(());
    };
    let Some(_lock) = desktop::instance_lock(&options.directory, options.background)? else {
        return Ok(());
    };
    #[cfg(target_os = "linux")]
    if options.startup_args.is_empty()
        && let Err(error) = desktop::register_launcher()
    {
        eprintln!("{APP_NAME} · Register desktop launcher: {error:#}");
    }
    let access = vault::prepare(&options.directory)?;

    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_app_id(APP_ID)
            .with_decorations(!theme::CUSTOM_TITLE_BAR)
            .with_inner_size([1220.0, 792.0])
            .with_min_inner_size([900.0, 610.0])
            .with_icon(egui::IconData {
                rgba: desktop::icon_pixels(),
                width: 64,
                height: 64,
            }),
        ..Default::default()
    };
    #[cfg(target_os = "windows")]
    let native = {
        use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetupCreateNew};

        let backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
        let mut setup = WgpuSetupCreateNew::without_display_handle();
        setup.instance_descriptor.backends = wgpu::Backends::from_env()
            .map(|requested| requested & backends)
            .filter(|requested| !requested.is_empty())
            .unwrap_or(backends);
        eframe::NativeOptions {
            renderer: eframe::Renderer::Wgpu,
            wgpu_options: WgpuConfiguration {
                wgpu_setup: setup.into(),
                ..Default::default()
            },
            ..native
        }
    };
    #[cfg(target_os = "linux")]
    let native = {
        use winit::platform::x11::EventLoopBuilderExtX11;
        // GNOME lacks Wayland data control. Focusing an XWayland window lets
        // Mutter transfer its current selection to the X11 clipboard backend.
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && std::env::var_os("DISPLAY").is_some()
            && std::env::var("XDG_CURRENT_DESKTOP")
                .is_ok_and(|name| name.to_ascii_lowercase().contains("gnome"))
        {
            eframe::NativeOptions {
                event_loop_builder: Some(Box::new(|builder| {
                    builder.with_x11();
                })),
                ..native
            }
        } else {
            native
        }
    };
    eframe::run_native(
        APP_NAME,
        native,
        Box::new(move |cc| match access {
            vault::Access::Ready(key) => {
                let store = open_store(&options, &key)?;
                Ok(Box::new(start_app(&cc.egui_ctx, store, options)?))
            }
            vault::Access::Locked(lock) => {
                Ok(Box::new(vault::LockedApp::new(&cc.egui_ctx, lock, options)))
            }
        }),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))
}

fn open_store(options: &Options, key: &[u8; 32]) -> Result<Arc<Store>> {
    let hostname = hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .unwrap_or_else(|| "This device".into());
    Ok(Arc::new(Store::open(&options.directory, &hostname, key)?))
}

fn start_app(ctx: &egui::Context, store: Arc<Store>, options: Options) -> Result<app::App> {
    let lan = Lan::start(Arc::clone(&store), options.port, true)?;
    app::App::new(ctx, store, lan, options)
}
