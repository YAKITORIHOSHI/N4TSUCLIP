use std::{
    fs,
    io::Write,
    path::Path,
    sync::{Arc, mpsc},
    thread,
};

use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use eframe::egui;
use n4tsuclip_core::{Store, has_encrypted_cache};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Options, app::App, desktop::APP_ID, open_store, start_app, theme};

type CacheKey = Zeroizing<[u8; 32]>;
const METADATA: &str = "vault.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protection", rename_all = "snake_case")]
enum Source {
    Keychain { id: Uuid },
    Passphrase { salt: [u8; 16] },
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    version: u8,
    #[serde(flatten)]
    source: Source,
}

pub enum Access {
    Ready(CacheKey),
    Locked(Lock),
}

#[derive(Clone)]
pub struct Lock {
    source: Source,
    setup: bool,
    issue: Option<String>,
}

pub fn prepare(directory: &Path) -> Result<Access> {
    match read_metadata(directory)? {
        Some(Source::Keychain { id }) => match load_keychain(id) {
            Ok(key) => Ok(Access::Ready(key)),
            Err(error) => Ok(Access::Locked(Lock {
                source: Source::Keychain { id },
                setup: false,
                issue: Some(format!("Unlock the system keychain and try again. {error}")),
            })),
        },
        Some(source @ Source::Passphrase { .. }) => Ok(Access::Locked(Lock {
            source,
            setup: false,
            issue: None,
        })),
        None => {
            ensure!(
                !has_encrypted_cache(directory)?,
                "The encrypted cache needs its original vault.json settings"
            );
            let id = Uuid::new_v4();
            match create_keychain_key(id) {
                Ok(key) => {
                    if let Err(error) = write_metadata(directory, &Source::Keychain { id }) {
                        let _ = keyring_entry(id).and_then(|entry| Ok(entry.delete_credential()?));
                        return Err(error);
                    }
                    Ok(Access::Ready(key))
                }
                Err(_) => {
                    let mut salt = [0; 16];
                    getrandom::fill(&mut salt)
                        .map_err(|error| anyhow!("Generate encryption salt: {error}"))?;
                    Ok(Access::Locked(Lock {
                        source: Source::Passphrase { salt },
                        setup: true,
                        issue: None,
                    }))
                }
            }
        }
    }
}

fn read_metadata(directory: &Path) -> Result<Option<Source>> {
    let bytes = match fs::read(directory.join(METADATA)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Read cache encryption settings"),
    };
    let metadata: Metadata =
        serde_json::from_slice(&bytes).context("Read cache encryption settings")?;
    ensure!(
        metadata.version == 1,
        "Unsupported cache encryption settings version"
    );
    Ok(Some(metadata.source))
}

fn write_metadata(directory: &Path, source: &Source) -> Result<()> {
    if let Some(existing) = read_metadata(directory)? {
        ensure!(&existing == source, "The cache encryption settings changed");
        return Ok(());
    }
    let mut file = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(
        file.as_file_mut(),
        &Metadata {
            version: 1,
            source: source.clone(),
        },
    )?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(directory.join(METADATA))?;
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

fn keyring_entry(id: Uuid) -> Result<keyring::Entry> {
    keyring::Entry::new(APP_ID, &id.to_string()).context("Open the system keychain")
}

fn load_keychain(id: Uuid) -> Result<CacheKey> {
    let secret = Zeroizing::new(
        keyring_entry(id)?
            .get_secret()
            .context("Read the cache key")?,
    );
    let bytes: [u8; 32] = secret
        .as_slice()
        .try_into()
        .context("Invalid cache key length")?;
    Ok(Zeroizing::new(bytes))
}

fn create_keychain_key(id: Uuid) -> Result<CacheKey> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(key.as_mut()).map_err(|error| anyhow!("Generate a cache key: {error}"))?;
    let entry = keyring_entry(id)?;
    entry
        .set_secret(key.as_ref())
        .context("Save the cache key in the system keychain")?;
    let verification = load_keychain(id).and_then(|saved| {
        ensure!(*saved == *key, "Could not verify the cache key");
        Ok(())
    });
    if verification.is_err() {
        let _ = entry.delete_credential();
    }
    verification?;
    Ok(key)
}

fn passphrase_key(passphrase: &str, salt: &[u8; 16]) -> Result<CacheKey> {
    let mut key = Zeroizing::new([0; 32]);
    let params = Params::new(65_536, 3, 4, Some(32)).map_err(|error| anyhow!("{error}"))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|error| anyhow!("Derive the cache key: {error}"))?;
    Ok(key)
}

pub struct LockedApp {
    lock: Lock,
    options: Options,
    passphrase: Zeroizing<String>,
    confirmation: Zeroizing<String>,
    job: Option<mpsc::Receiver<Result<Arc<Store>>>>,
    app: Option<App>,
}

impl LockedApp {
    pub fn new(ctx: &egui::Context, lock: Lock, mut options: Options) -> Self {
        theme::install(ctx);
        options.background = false;
        options.needs_unlock = true;
        Self {
            lock,
            options,
            passphrase: Zeroizing::default(),
            confirmation: Zeroizing::default(),
            job: None,
            app: None,
        }
    }

    fn unlock(&mut self, ctx: &egui::Context) {
        if self.lock.setup
            && (self.passphrase.chars().count() < 12 || self.passphrase != self.confirmation)
        {
            self.lock.issue =
                Some("Use at least 12 characters and enter the same passphrase twice.".into());
            return;
        }
        let passphrase = std::mem::take(&mut self.passphrase);
        self.confirmation = Zeroizing::default();
        self.lock.issue = None;
        let source = self.lock.source.clone();
        let options = self.options.clone();
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        let repaint = ctx.clone();
        thread::spawn(move || {
            let result = (|| {
                let key = match &source {
                    Source::Keychain { id } => load_keychain(*id)?,
                    Source::Passphrase { salt } => {
                        let key = passphrase_key(&passphrase, salt)?;
                        write_metadata(&options.directory, &source)?;
                        key
                    }
                };
                drop(passphrase);
                open_store(&options, &key)
            })();
            let _ = sender.send(result);
            repaint.request_repaint_of(egui::ViewportId::ROOT);
        });
    }
}

impl eframe::App for LockedApp {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(job) = &self.job
            && !ctx.input(|input| input.viewport().close_requested())
        {
            let result = match job.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow!("The cache unlock stopped")))
                }
            };
            if let Some(result) = result {
                self.job = None;
                match result.and_then(|store| start_app(ctx, store, self.options.clone())) {
                    Ok(app) => self.app = Some(app),
                    Err(error) => self.lock.issue = Some(format!("{error:#}")),
                }
            }
        }
        if let Some(app) = &mut self.app {
            app.logic(ctx, frame);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.ui(ui, frame);
            return;
        }

        theme::title_bar(ui);
        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.2).min(170.0));
                ui.set_max_width(425.0);
                theme::card(theme::CARD, 20).show(ui, |ui| {
                    ui.set_width(390.0);
                    theme::title(ui, if self.lock.setup { "Protect your local cache" } else { "Unlock your local cache" });
                    if self.lock.setup {
                        ui.label("Set a passphrase to encrypt saved addresses, keys, and conversations on this device.");
                    }
                    let mut submit = false;
                    let busy = self.job.is_some();
                    ui.add_enabled_ui(!busy, |ui| {
                        let can_submit = if matches!(self.lock.source, Source::Passphrase { .. }) {
                            let password = ui.add(theme::field(&mut self.passphrase, "Passphrase").password(true).char_limit(1024).desired_width(390.0));
                            let last_field = if self.lock.setup {
                                ui.add(theme::field(&mut self.confirmation, "Confirm passphrase").password(true).char_limit(1024).desired_width(390.0))
                            } else { password };
                            submit = last_field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            !self.passphrase.is_empty()
                        } else { true };
                        let action = if self.lock.setup { "Encrypt and continue" } else { "Unlock" };
                        submit = ui.add_enabled_ui(can_submit, |ui| theme::action(ui, action, true).clicked()).inner
                            || (can_submit && submit);
                    });
                    if submit {
                        self.unlock(ui.ctx());
                    }
                    if busy {
                        ui.label("Unlocking…");
                    }
                    if let Some(issue) = &self.lock.issue {
                        ui.label(theme::text(issue, 13.0, theme::RED));
                    }
                });
            });
        });
    }
}
