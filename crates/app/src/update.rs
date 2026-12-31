//! Keeps the desktop app up to date. The running app downloads and checks a release, then hands
//! over to a copy of itself that installs it once the app has closed completely.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui;
use n4tsuclip_core::{Release, check_for_update, download_update};
use serde::{Deserialize, Serialize};

use crate::desktop;

const FIRST_CHECK: Duration = Duration::from_secs(12);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(20 * 60);
const CLOSE_TIME: Duration = Duration::from_secs(60);
const HELPER: &str = "N4TSUCLIP-Updater";
const PLAN: &str = "plan.json";

#[derive(Clone)]
pub enum State {
    Idle,
    Checking,
    Current,
    /// This copy cannot replace itself, so the release page has to do.
    Available(Release),
    Downloading {
        version: String,
        size: u64,
        total: u64,
    },
    Ready {
        release: Release,
        package: PathBuf,
    },
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    Installer,
    Portable,
}

#[derive(Serialize, Deserialize)]
struct Plan {
    kind: Kind,
    version: String,
    package: PathBuf,
    executable: PathBuf,
    directory: PathBuf,
    arguments: Vec<String>,
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    automatic: Arc<AtomicBool>,
    checks: mpsc::Sender<()>,
    directory: PathBuf,
    executable: PathBuf,
}

impl Updater {
    pub fn start(directory: &Path, automatic: bool, ctx: egui::Context) -> Result<Self> {
        let executable = std::env::current_exe()?;
        let state = Arc::new(Mutex::new(State::Idle));
        let automatic = Arc::new(AtomicBool::new(automatic));
        let (checks, requested) = mpsc::channel();
        let worker = Worker {
            state: Arc::clone(&state),
            folder: directory.join("updates"),
            kind: install_kind(&executable),
            ctx,
        };
        thread::Builder::new()
            .name("n4tsuclip-update".into())
            .spawn({
                let automatic = Arc::clone(&automatic);
                move || worker.run(&requested, &automatic)
            })?;
        Ok(Self {
            state,
            automatic,
            checks,
            directory: directory.to_owned(),
            executable,
        })
    }

    pub fn state(&self) -> State {
        self.state.lock().expect("update state").clone()
    }

    pub fn ready(&self) -> Option<Release> {
        match &*self.state.lock().expect("update state") {
            State::Ready { release, .. } => Some(release.clone()),
            _ => None,
        }
    }

    pub fn set_automatic(&self, automatic: bool) {
        if !self.automatic.swap(automatic, Ordering::Relaxed) && automatic {
            self.check();
        }
    }

    pub fn check(&self) {
        let _ = self.checks.send(());
    }

    /// Starts the helper. The caller closes the app right after this returns.
    pub fn install(&self, startup_args: &[String], background: bool) -> Result<()> {
        let State::Ready { release, package } = self.state() else {
            bail!("The update is not ready yet");
        };
        let kind = install_kind(&self.executable).context("This copy cannot update itself")?;
        let folder = package.parent().context("Locate the update folder")?;
        let mut arguments = startup_args.to_vec();
        if background {
            arguments.push("--background".into());
        }
        let plan = folder.join(PLAN);
        fs::write(
            &plan,
            serde_json::to_vec(&Plan {
                kind,
                version: release.version,
                package: package.clone(),
                executable: self.executable.clone(),
                directory: self.directory.clone(),
                arguments,
            })?,
        )?;
        let helper = folder.join(format!("{HELPER}{}", std::env::consts::EXE_SUFFIX));
        fs::copy(&self.executable, &helper).context("Prepare the update helper")?;
        let mut command = Command::new(&helper);
        command.arg("--apply-update").arg(&plan);
        detach(&mut command)
            .spawn()
            .context("Start the update helper")?;
        Ok(())
    }
}

struct Worker {
    state: Arc<Mutex<State>>,
    folder: PathBuf,
    kind: Option<Kind>,
    ctx: egui::Context,
}

impl Worker {
    fn run(self, requested: &mpsc::Receiver<()>, automatic: &AtomicBool) {
        clean(&self.folder);
        let mut wait = FIRST_CHECK;
        loop {
            let asked = match requested.recv_timeout(wait) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            wait = CHECK_EVERY;
            if !asked && !automatic.load(Ordering::Relaxed) {
                continue;
            }
            let previous = self.state.lock().expect("update state").clone();
            if !matches!(previous, State::Ready { .. }) {
                self.show(State::Checking);
            }
            match self.fetch() {
                Ok(state) => self.show(state),
                // Keep a downloaded update usable when a later check has no connection.
                Err(_) if matches!(previous, State::Ready { .. }) => {}
                Err(error) => {
                    wait = RETRY_AFTER;
                    self.show(State::Failed(format!("{error:#}")));
                }
            }
        }
    }

    fn fetch(&self) -> Result<State> {
        let Some(release) = check_for_update()? else {
            return Ok(State::Current);
        };
        let name = match self.kind {
            Some(Kind::Installer) => release.windows_installer(),
            Some(Kind::Portable) => match Release::portable() {
                Some(name) => name.to_owned(),
                None => return Ok(State::Available(release)),
            },
            None => return Ok(State::Available(release)),
        };
        if !release.has_asset(&name) {
            return Ok(State::Available(release));
        }
        let mut shown = Instant::now();
        let package = download_update(&release, &name, &self.folder, |size, total| {
            if shown.elapsed() > Duration::from_millis(250) {
                shown = Instant::now();
                self.show(State::Downloading {
                    version: release.version.clone(),
                    size,
                    total,
                });
            }
        })?;
        Ok(State::Ready { release, package })
    }

    fn show(&self, state: State) {
        *self.state.lock().expect("update state") = state;
        self.ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

fn install_kind(executable: &Path) -> Option<Kind> {
    #[cfg(target_os = "linux")]
    if executable == Path::new(desktop::PACKAGED_EXECUTABLE) {
        return None;
    }
    let folder = executable.parent()?;
    // Cargo keeps its own files next to a development build.
    if folder.join("deps").is_dir() && folder.join("incremental").is_dir() {
        return None;
    }
    if cfg!(target_os = "macos") {
        return None;
    }
    #[cfg(target_os = "windows")]
    if windows_registry::CURRENT_USER
        .open(r"Software\N4TSUCLIP\Installer")
        .and_then(|key| key.get_string("Executable"))
        .is_ok_and(|saved| {
            saved.eq_ignore_ascii_case(executable.to_string_lossy().trim_start_matches(r"\\?\"))
        })
    {
        return Some(Kind::Installer);
    }
    Some(Kind::Portable)
}

/// Removes the installer, the helper, and their plan after an update.
fn clean(folder: &Path) {
    for _ in 0..20 {
        match fs::remove_dir_all(folder) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            // The helper that started this app can take a moment to exit.
            Err(_) => thread::sleep(Duration::from_millis(500)),
        }
    }
}

fn detach(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

/// Runs in the helper copy. It waits for the app to close, installs, and opens the app again.
pub fn apply(plan: &Path) -> Result<()> {
    let plan: Plan = serde_json::from_slice(&fs::read(plan)?)?;
    let until = Instant::now() + CLOSE_TIME;
    let lock = loop {
        if let Some(lock) = desktop::instance_lock(&plan.directory, true, false)? {
            break lock;
        }
        ensure!(
            Instant::now() < until,
            "N4TSUCLIP did not close for the update"
        );
        thread::sleep(Duration::from_millis(200));
    };
    let result = install(&plan, until);
    let _ = fs::remove_file(&plan.package);
    drop(lock);
    let mut command = Command::new(&plan.executable);
    command.args(&plan.arguments);
    match &result {
        Ok(()) => command.arg("--updated-to").arg(&plan.version),
        Err(error) => command.arg("--update-failed").arg(format!("{error:#}")),
    };
    detach(&mut command)
        .spawn()
        .context("Open N4TSUCLIP again")?;
    result
}

fn install(plan: &Plan, until: Instant) -> Result<()> {
    // The lock is released a moment before the process ends and Windows frees its file.
    while cfg!(windows)
        && plan.executable.exists()
        && fs::OpenOptions::new()
            .write(true)
            .open(&plan.executable)
            .is_err()
        && Instant::now() < until
    {
        thread::sleep(Duration::from_millis(200));
    }
    match plan.kind {
        Kind::Installer => {
            let status = Command::new("msiexec.exe")
                .arg("/i")
                .arg(&plan.package)
                .args(["/passive", "/norestart"])
                .status()
                .context("Start Windows Installer")?;
            // 3010 means installed, with a restart suggested.
            ensure!(
                matches!(status.code(), Some(0 | 3010)),
                "Windows Installer stopped with code {}",
                status.code().unwrap_or(-1)
            );
            Ok(())
        }
        Kind::Portable => replace(&plan.package, &plan.executable, &plan.version),
    }
}

fn replace(package: &Path, executable: &Path, version: &str) -> Result<()> {
    let folder = executable.parent().context("Locate the app folder")?;
    let mut staged = tempfile::Builder::new()
        .prefix(".n4tsuclip-")
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(folder)
        .with_context(|| format!("{} cannot be written to", folder.display()))?;
    std::io::copy(&mut fs::File::open(package)?, staged.as_file_mut())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(executable).map_or(0o755, |file| file.permissions().mode());
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(mode | 0o500))?;
    }
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path();
    // Try the new version before it replaces one that works.
    let check = detach(&mut Command::new(&staged))
        .arg("--version")
        .stdout(Stdio::piped())
        .output()
        .context("The new version does not start on this system")?;
    ensure!(
        check.status.success()
            && (cfg!(windows) || String::from_utf8_lossy(&check.stdout).contains(version)),
        "The new version does not start on this system"
    );
    let mut staged = staged;
    for attempt in 0.. {
        match staged.persist(executable) {
            Ok(()) => return Ok(()),
            // Virus scanners hold new programs open for a few seconds on Windows.
            Err(error) if cfg!(windows) && attempt < 30 => {
                staged = error.path;
                thread::sleep(Duration::from_millis(500));
            }
            Err(error) => return Err(error.error).context("Replace the app"),
        }
    }
    unreachable!("the loop returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_portable_update_replaces_the_app_only_when_the_new_one_starts() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let folder = tempfile::tempdir()?;
        let app = folder.path().join("UBUNTU");
        let package = folder.path().join("package");
        fs::write(&app, "#!/bin/sh\necho old\n")?;
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755))?;

        fs::write(&package, "#!/bin/sh\nexit 1\n")?;
        assert!(replace(&package, &app, "9.9.9").is_err());
        assert_eq!(fs::read_to_string(&app)?, "#!/bin/sh\necho old\n");

        fs::write(&package, "#!/bin/sh\necho N4TSUCLIP 9.9.9\n")?;
        replace(&package, &app, "9.9.9")?;
        assert_eq!(fs::read(&app)?, fs::read(&package)?);
        assert_eq!(fs::metadata(&app)?.permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_dir(folder.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn development_builds_never_replace_themselves() -> Result<()> {
        let folder = tempfile::tempdir()?;
        for name in ["deps", "incremental"] {
            fs::create_dir(folder.path().join(name))?;
        }
        assert_eq!(install_kind(&folder.path().join("n4tsuclip")), None);
        Ok(())
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn debian_packages_use_the_download_page_for_updates() {
        assert_eq!(install_kind(Path::new(desktop::PACKAGED_EXECUTABLE)), None);
    }
}
