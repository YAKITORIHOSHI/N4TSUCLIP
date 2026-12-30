use std::{
    fs::DirBuilder,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params, types::Type};
use uuid::Uuid;

use crate::{
    Endpoint, conversation,
    model::{
        Check, ClipKinds, ConversationEntry, ConversationSummary, CopyDevice, Device, Direction,
        HistoryEntry, Item, Kind, LastCopy, Peer, Settings, Stats, TransferState, now, valid_name,
    },
    storage,
    wire::{Header, noise_builder},
};

const OUTBOX_ROWS: usize = 128;
const OUTBOX_BYTES: usize = 128 * 1024 * 1024;
const RETAIN_ROWS: usize = 250;
const RETAIN_BYTES: usize = 160 * 1024 * 1024;
const MESSAGE_PARTS: usize = 3;
const RETAIN_ROUTES: usize = 6;
/// Connection failures stop here, so a returning device is retried within seconds.
const CONNECTION_ATTEMPTS: u32 = 2;
pub(crate) const RETAIN_CHECKS: usize = 100;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    private_key BLOB NOT NULL CHECK (length(private_key) = 32)
);
CREATE TABLE IF NOT EXISTS settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    sync INTEGER NOT NULL DEFAULT 0,
    notifications INTEGER NOT NULL DEFAULT 1,
    close_to_tray INTEGER NOT NULL DEFAULT 1,
    share_all INTEGER NOT NULL DEFAULT 0,
    auto_update INTEGER NOT NULL DEFAULT 1,
    paused_until INTEGER NOT NULL DEFAULT 0,
    quick_panel INTEGER NOT NULL DEFAULT 1,
    keep_history INTEGER NOT NULL DEFAULT 0,
    auto_paste INTEGER,
    paste_grant TEXT,
    shortcut_allowed INTEGER NOT NULL DEFAULT 0,
    reduce_motion INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO settings (singleton) VALUES (1);
CREATE TABLE IF NOT EXISTS peers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    public_key BLOB NOT NULL UNIQUE CHECK (length(public_key) = 32),
    address TEXT NOT NULL,
    send_copies INTEGER NOT NULL DEFAULT 0,
    apply_copies INTEGER NOT NULL DEFAULT 0,
    endpoint TEXT,
    online_owner TEXT,
    online_peer TEXT,
    clip_kinds INTEGER NOT NULL DEFAULT 7
);
CREATE TABLE IF NOT EXISTS peer_routes (
    peer_id TEXT NOT NULL,
    address TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (peer_id, address)
);
CREATE TABLE IF NOT EXISTS online_sessions (
    project TEXT PRIMARY KEY,
    session TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS activity (
    row INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL,
    peer_id TEXT NOT NULL DEFAULT '',
    peer_name TEXT NOT NULL DEFAULT '',
    direction INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    preview TEXT NOT NULL,
    data BLOB NOT NULL,
    digest BLOB NOT NULL,
    at INTEGER NOT NULL,
    state INTEGER NOT NULL DEFAULT 0,
    automatic INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    conversation_id TEXT NOT NULL DEFAULT '',
    message_group TEXT,
    applied INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS panel_picks (
    kind INTEGER NOT NULL,
    value TEXT NOT NULL,
    label TEXT NOT NULL,
    at INTEGER NOT NULL,
    favorite INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (kind, value)
);
CREATE INDEX IF NOT EXISTS activity_queue ON activity (state, peer_id, row);
CREATE TABLE IF NOT EXISTS clipboard_payloads (
    id TEXT PRIMARY KEY,
    data BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS activity_shared_payload ON activity (id, state) WHERE automatic=2;
CREATE VIEW IF NOT EXISTS activity_payloads AS
    SELECT a.*, coalesce(shared.data, a.data) AS payload,
        coalesce(length(shared.data), length(a.data)) AS payload_size
    FROM activity a LEFT JOIN clipboard_payloads shared ON a.automatic=2 AND a.id=shared.id;
CREATE TRIGGER IF NOT EXISTS delete_unused_clipboard_payload AFTER DELETE ON activity
WHEN OLD.automatic=2
BEGIN
    DELETE FROM clipboard_payloads WHERE id=OLD.id
        AND NOT EXISTS (SELECT 1 FROM activity WHERE automatic=2 AND id=OLD.id);
END;
CREATE TABLE IF NOT EXISTS receipts (
    peer_id TEXT NOT NULL,
    id TEXT NOT NULL,
    digest BLOB NOT NULL,
    PRIMARY KEY (peer_id, id)
);
CREATE TABLE IF NOT EXISTS applied_reports (
    peer_id TEXT NOT NULL,
    id TEXT NOT NULL,
    PRIMARY KEY (peer_id, id)
);
CREATE TABLE IF NOT EXISTS deleted_media_receipts (
    peer_id TEXT NOT NULL,
    id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    kind INTEGER NOT NULL,
    digest BLOB NOT NULL,
    size INTEGER NOT NULL,
    file_name TEXT,
    PRIMARY KEY (peer_id, id, conversation_id)
);
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    peer_id TEXT NOT NULL,
    public_key BLOB NOT NULL CHECK (length(public_key) = 32),
    dirty INTEGER NOT NULL DEFAULT 0,
    UNIQUE (peer_id, public_key)
);
CREATE TABLE IF NOT EXISTS conversation_status (
    message_row INTEGER PRIMARY KEY,
    dispatched INTEGER NOT NULL DEFAULT 0,
    seen INTEGER NOT NULL DEFAULT 0,
    my_reaction TEXT,
    peer_reaction TEXT,
    revision INTEGER NOT NULL DEFAULT 0,
    acknowledged_revision INTEGER NOT NULL DEFAULT 0,
    peer_revision INTEGER NOT NULL DEFAULT 0,
    unread_reaction_at INTEGER
);
CREATE TRIGGER IF NOT EXISTS delete_conversation_status AFTER DELETE ON activity
BEGIN
    DELETE FROM conversation_status WHERE message_row=OLD.row;
END;
CREATE TABLE IF NOT EXISTS conversation_removals (
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    grouped INTEGER NOT NULL,
    direction INTEGER NOT NULL,
    pending INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (conversation_id, message_id, grouped, direction)
);
CREATE INDEX IF NOT EXISTS conversation_pending_removals
    ON conversation_removals (conversation_id, retry_at, message_id)
    WHERE direction=2 AND pending=1;
CREATE TABLE IF NOT EXISTS connection_checks (
    target TEXT NOT NULL,
    message TEXT NOT NULL,
    success INTEGER NOT NULL,
    at INTEGER NOT NULL
);";

/// Binds ?2 to the Online account, or NULL for peers on the LAN route.
const ELIGIBLE: &str = "WITH eligible AS (
    SELECT a.row, a.peer_id, a.attempts, a.retry_at, a.kind, a.id, a.at FROM activity a
    JOIN peers p ON p.id=a.peer_id CROSS JOIN settings s
    WHERE a.state=1 AND p.online_owner IS ?2 AND (a.automatic=0 OR (s.sync AND (
        (a.automatic=1 AND p.send_copies) OR (a.automatic=2 AND s.share_all))
        AND p.clip_kinds & (CASE a.kind WHEN 0 THEN 1 WHEN 1 THEN 2 ELSE 4 END)))
    AND (a.conversation_id='' OR EXISTS(SELECT 1 FROM conversations c
        WHERE c.id=a.conversation_id AND c.peer_id=p.id AND c.public_key=p.public_key))
)";

pub struct Store {
    connection: Mutex<Connection>,
    directory: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Outgoing {
    pub row: i64,
    pub id: Uuid,
    pub peer: Uuid,
    pub attempts: u32,
    pub kind: Kind,
}

impl Store {
    pub fn open(directory: &Path, default_name: &str, key: &[u8; 32]) -> Result<Self> {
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
        let connection = storage::open(directory, key)?;
        connection.execute_batch(SCHEMA)?;
        let has_conversation: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('activity') WHERE name='conversation_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_conversation {
            connection.execute_batch(
                "ALTER TABLE activity ADD COLUMN conversation_id TEXT NOT NULL DEFAULT '';",
            )?;
        }
        let has_message_group: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('activity') WHERE name='message_group')",
            [],
            |row| row.get(0),
        )?;
        if !has_message_group {
            connection.execute_batch("ALTER TABLE activity ADD COLUMN message_group TEXT;")?;
        }
        let has_unread_reactions: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('conversation_status')
             WHERE name='unread_reaction_at')",
            [],
            |row| row.get(0),
        )?;
        if !has_unread_reactions {
            connection.execute_batch(
                "ALTER TABLE conversation_status ADD COLUMN unread_reaction_at INTEGER;",
            )?;
        }
        let has_endpoint: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peers') WHERE name='endpoint')",
            [],
            |row| row.get(0),
        )?;
        if !has_endpoint {
            connection.execute_batch("ALTER TABLE peers ADD COLUMN endpoint TEXT;")?;
        }
        let has_online_route: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peers') WHERE name='online_owner')",
            [],
            |row| row.get(0),
        )?;
        if !has_online_route {
            let migration = connection.unchecked_transaction()?;
            migration.execute_batch(
                "ALTER TABLE peers ADD COLUMN online_owner TEXT;
                ALTER TABLE peers ADD COLUMN online_peer TEXT;",
            )?;
            migration.commit()?;
        }
        let has_share_all: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('settings') WHERE name='share_all')",
            [],
            |row| row.get(0),
        )?;
        if !has_share_all {
            connection.execute_batch(
                "ALTER TABLE settings ADD COLUMN share_all INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        let has_auto_update: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('settings') WHERE name='auto_update')",
            [],
            |row| row.get(0),
        )?;
        if !has_auto_update {
            connection.execute_batch(
                "ALTER TABLE settings ADD COLUMN auto_update INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        for (table, column, definition) in [
            ("settings", "paused_until", "INTEGER NOT NULL DEFAULT 0"),
            ("peers", "clip_kinds", "INTEGER NOT NULL DEFAULT 7"),
            ("activity", "applied", "INTEGER NOT NULL DEFAULT 0"),
            ("settings", "quick_panel", "INTEGER NOT NULL DEFAULT 1"),
            ("settings", "keep_history", "INTEGER NOT NULL DEFAULT 0"),
            ("settings", "auto_paste", "INTEGER"),
            ("settings", "paste_grant", "TEXT"),
            ("settings", "shortcut_allowed", "INTEGER NOT NULL DEFAULT 0"),
            ("settings", "reduce_motion", "INTEGER NOT NULL DEFAULT 0"),
            ("activity", "pinned", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
                [table, column],
                |row| row.get(0),
            )?;
            if !exists {
                connection.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {definition};"
                ))?;
            }
        }
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS activity_conversation ON activity (conversation_id, id, direction)
             WHERE conversation_id != '';
             CREATE INDEX IF NOT EXISTS activity_message_group ON activity (
                conversation_id, coalesce(message_group, id), direction
             );
             CREATE VIEW IF NOT EXISTS visible_activity AS
                SELECT a.* FROM activity a WHERE a.state!=3 AND NOT EXISTS (
                    SELECT 1 FROM conversation_removals r WHERE r.conversation_id=a.conversation_id
                    AND r.message_id=coalesce(a.message_group, a.id)
                    AND r.grouped=(a.message_group IS NOT NULL) AND r.direction=a.direction
                );",
        )?;
        conversation::recover_missing(&connection, directory)?;
        let store = Self {
            connection: Mutex::new(connection),
            directory: directory.to_owned(),
        };

        if store.device().is_err_and(|error| {
            matches!(
                error.downcast_ref(),
                Some(rusqlite::Error::QueryReturnedNoRows)
            )
        }) {
            let key = noise_builder()?.generate_keypair()?.private;
            let name = if valid_name(default_name) {
                default_name
            } else {
                "This device"
            };
            store.db()?.execute(
                "INSERT OR IGNORE INTO identity (singleton, id, name, private_key) VALUES (1, ?1, ?2, ?3)",
                params![Uuid::new_v4().to_string(), name, key],
            )?;
        }
        store.device()?;
        Ok(store)
    }

    pub(crate) fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("Local storage is unavailable"))
    }

    pub fn device(&self) -> Result<Device> {
        Ok(self.db()?.query_row(
            "SELECT id, name FROM identity WHERE singleton = 1",
            [],
            |row| {
                Ok(Device {
                    id: parse(row, 0)?,
                    name: row.get(1)?,
                    platform: std::env::consts::OS.to_owned(),
                })
            },
        )?)
    }

    pub fn rename(&self, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(valid_name(name), "Enter a device name up to 96 bytes");
        self.db()?
            .execute("UPDATE identity SET name = ?1 WHERE singleton = 1", [name])?;
        Ok(())
    }

    pub(crate) fn private_key(&self) -> Result<[u8; 32]> {
        Ok(self.db()?.query_row(
            "SELECT private_key FROM identity WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn online_session(&self, project: &str) -> Result<Option<String>> {
        Ok(self
            .db()?
            .query_row(
                "SELECT session FROM online_sessions WHERE project=?1",
                [project],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn save_online_session(&self, project: &str, session: Option<&str>) -> Result<()> {
        let db = self.db()?;
        if let Some(session) = session {
            db.execute(
                "INSERT INTO online_sessions (project, session) VALUES (?1, ?2)
                ON CONFLICT(project) DO UPDATE SET session=excluded.session",
                params![project, session],
            )?;
        } else {
            db.execute("DELETE FROM online_sessions WHERE project=?1", [project])?;
        }
        Ok(())
    }

    pub fn settings(&self) -> Result<Settings> {
        let db = self.db()?;
        Ok(read_settings(&db)?)
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        self.db()?.execute(
            "UPDATE settings SET sync=?1, notifications=?2, close_to_tray=?3, share_all=?4, auto_update=?5,
             quick_panel=?6, keep_history=?7, auto_paste=?8,
             paused_until=CASE WHEN ?1 THEN 0 ELSE ?9 END, reduce_motion=?10 WHERE singleton=1",
            params![
                settings.sync,
                settings.notifications,
                settings.close_to_tray,
                settings.share_all,
                settings.auto_update,
                settings.quick_panel,
                settings.keep_history,
                settings.auto_paste,
                settings.paused_until,
                settings.reduce_motion,
            ],
        )?;
        Ok(())
    }

    /// Turns clipboard sync off and on again after some time. Copies made meanwhile stay here.
    pub fn pause_sync(&self, seconds: i64) -> Result<()> {
        self.db()?.execute(
            "UPDATE settings SET sync=0, paused_until=?1 WHERE singleton=1 AND (sync OR paused_until>0)",
            [now() + seconds.max(1)],
        )?;
        Ok(())
    }

    /// Ends a timed pause whose time is up. Returns whether sync was turned on.
    pub fn resume_sync_if_due(&self) -> Result<bool> {
        Ok(self.db()?.execute(
            "UPDATE settings SET sync=1, paused_until=0
             WHERE singleton=1 AND NOT sync AND paused_until>0 AND paused_until<=?1",
            [now()],
        )? != 0)
    }

    pub fn peers(&self) -> Result<Vec<Peer>> {
        let connection = self.db()?;
        let mut query = connection.prepare(
            "SELECT id, name, platform, public_key, address, send_copies, apply_copies, endpoint, online_owner, online_peer, clip_kinds
             FROM peers ORDER BY name COLLATE NOCASE, id",
        )?;
        Ok(query
            .query_map([], read_peer)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn peer(&self, id: Uuid) -> Result<Option<Peer>> {
        let db = self.db()?;
        Ok(read_peer_by_id(&db, id)?)
    }

    pub(crate) fn authenticate(&self, id: Uuid, key: &[u8; 32]) -> Result<Peer> {
        self.peer(id)?
            .filter(|peer| &peer.public_key == key)
            .context("This device must be paired first")
    }

    pub(crate) fn trust(
        &self,
        device: &Device,
        key: &[u8; 32],
        address: SocketAddr,
        endpoint: Option<&Endpoint>,
    ) -> Result<()> {
        self.trust_device(device, key, address, endpoint, None)
    }

    pub(crate) fn trust_online(
        &self,
        device: &Device,
        key: &[u8; 32],
        owner: Uuid,
        peer: Uuid,
    ) -> Result<()> {
        self.trust_device(
            device,
            key,
            ([0, 0, 0, 0], 0).into(),
            None,
            Some((owner, peer)),
        )
    }

    pub(crate) fn check_peer_key(&self, device: &Device, key: &[u8; 32]) -> Result<()> {
        let db = self.db()?;
        check_peer_key(&db, device.id, key)
    }

    fn trust_device(
        &self,
        device: &Device,
        key: &[u8; 32],
        address: SocketAddr,
        endpoint: Option<&Endpoint>,
        online: Option<(Uuid, Uuid)>,
    ) -> Result<()> {
        let conn = self.db()?;
        check_peer_key(&conn, device.id, key)?;
        let owner = online.map(|(owner, _)| owner.to_string());
        let remote = online.map(|(_, peer)| peer.to_string());
        conn.execute(
            "INSERT INTO peers (id, name, platform, public_key, address, endpoint, online_owner, online_peer)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, platform=excluded.platform,
                 address=CASE WHEN excluded.online_owner IS NULL THEN excluded.address ELSE peers.address END,
                 endpoint=coalesce(excluded.endpoint, peers.endpoint),
                 online_owner=excluded.online_owner, online_peer=excluded.online_peer
             WHERE peers.public_key=excluded.public_key",
            params![device.id.to_string(), device.name, device.platform, key, address.to_string(), endpoint.map(ToString::to_string), owner, remote],
        )?;
        Ok(())
    }

    pub(crate) fn note_address(&self, peer: &Peer, address: SocketAddr) -> Result<()> {
        if peer.address != address {
            let mut db = self.db()?;
            let tx = db.transaction()?;
            let id = peer.device.id.to_string();
            if tx.execute(
                "UPDATE peers SET address=?1 WHERE id=?2 AND public_key=?3",
                params![address.to_string(), id, peer.public_key],
            )? == 1
            {
                // Keep the address that worked before for when this device changes networks.
                for (address, at) in [(peer.address, now() - 1), (address, now())] {
                    if address.port() != 0 {
                        tx.execute(
                            "INSERT INTO peer_routes (peer_id, address, at) VALUES (?1, ?2, ?3)
                             ON CONFLICT(peer_id, address) DO UPDATE SET at=excluded.at",
                            params![id, address.to_string(), at],
                        )?;
                    }
                }
                tx.execute(
                    "DELETE FROM peer_routes WHERE peer_id=?1 AND address NOT IN (
                        SELECT address FROM peer_routes WHERE peer_id=?1 ORDER BY at DESC, rowid DESC LIMIT ?2
                    )",
                    params![id, RETAIN_ROUTES as i64],
                )?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub(crate) fn routes(&self, peer: Uuid) -> Result<Vec<SocketAddr>> {
        let db = self.db()?;
        let mut statement =
            db.prepare("SELECT address FROM peer_routes WHERE peer_id=?1 ORDER BY at DESC")?;
        let saved = statement
            .query_map([peer.to_string()], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(saved
            .iter()
            .filter_map(|value| value.parse().ok())
            .collect())
    }

    pub(crate) fn recent_checks(&self) -> Result<Vec<Check>> {
        let conn = self.db()?;
        let mut statement = conn.prepare(
            "SELECT target, message, success, at FROM connection_checks ORDER BY rowid DESC LIMIT ?1",
        )?;
        Ok(statement
            .query_map([RETAIN_CHECKS as i64], |row| {
                Ok(Check {
                    target: row.get(0)?,
                    message: row.get(1)?,
                    success: row.get(2)?,
                    at: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn record_check(&self, check: &Check) -> Result<()> {
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO connection_checks (target, message, success, at) VALUES (?1, ?2, ?3, ?4)",
            params![check.target, check.message, check.success, check.at],
        )?;
        tx.execute(
            "DELETE FROM connection_checks WHERE rowid IN (
            SELECT rowid FROM connection_checks ORDER BY rowid DESC LIMIT -1 OFFSET ?1
        )",
            [RETAIN_CHECKS as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_peer_sync(&self, id: Uuid, send: bool, apply: bool) -> Result<()> {
        ensure!(
            self.db()?.execute(
                "UPDATE peers SET send_copies=?1, apply_copies=?2 WHERE id=?3",
                params![send, apply, id.to_string()],
            )? == 1,
            "Device is no longer paired"
        );
        Ok(())
    }

    pub fn set_peer_clips(&self, id: Uuid, clips: ClipKinds) -> Result<()> {
        ensure!(
            self.db()?.execute(
                "UPDATE peers SET clip_kinds=?1 WHERE id=?2",
                params![clips.bits(), id.to_string()],
            )? == 1,
            "Device is no longer paired"
        );
        Ok(())
    }

    /// Whether any paired device takes this kind of copy from here.
    pub fn sends(&self, kind: Kind) -> Result<bool> {
        let share_all = self.settings()?.share_all;
        Ok(self
            .peers()?
            .iter()
            .any(|peer| (share_all || peer.send_copies) && peer.clips.allows(kind)))
    }

    /// Whether a received copy may replace this device's clipboard.
    pub fn applies(&self, peer: Uuid, kind: Kind) -> Result<bool> {
        Ok(self.settings()?.sync
            && self
                .peer(peer)?
                .is_some_and(|peer| peer.apply_copies && peer.clips.allows(kind)))
    }

    pub fn forget(&self, id: Uuid) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute("DELETE FROM peers WHERE id=?1", [id.to_string()])?;
        tx.execute("DELETE FROM peer_routes WHERE peer_id=?1", [id.to_string()])?;
        tx.execute(
            "UPDATE activity SET state=3, last_error=NULL WHERE state=1 AND peer_id=?1",
            [id.to_string()],
        )?;
        trim_history(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn queue(&self, id: Uuid, item: &Item) -> Result<i64> {
        self.queue_items(id, &[item])
    }

    /// Commit a composer's text and attachments together so a retry cannot duplicate a partial send.
    pub fn queue_items(&self, id: Uuid, items: &[&Item]) -> Result<i64> {
        ensure!(!items.is_empty(), "Add a message or attachment first");
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let peer = read_peer_by_id(&tx, id)?.context("Pair a device before sending")?;
        let (rows, bytes) = queue_usage(&tx)?;
        ensure!(
            items.len() <= OUTBOX_ROWS.saturating_sub(rows)
                && items.iter().map(|item| item.data.len()).sum::<usize>()
                    <= OUTBOX_BYTES.saturating_sub(bytes),
            "Outbox is full. Deliver or cancel queued items first."
        );
        let group = ((2..=MESSAGE_PARTS).contains(&items.len())
            && items.iter().all(|item| item.kind.is_conversation()))
        .then(Uuid::now_v7);
        let mut row = 0;
        for item in items {
            row = insert_item(
                &tx,
                item,
                Uuid::now_v7(),
                Entry::Outgoing(&peer, SendMode::Manual),
                group,
            )?;
        }
        tx.commit()?;
        Ok(row)
    }

    /// Returns the number queued and the number skipped because the outbox filled.
    pub fn capture(&self, item: &Item) -> Result<(usize, usize)> {
        self.capture_if_mode(item, None)
    }

    /// A clipboard watcher can pass the mode in effect when it read the clipboard.
    pub fn capture_if_mode(
        &self,
        item: &Item,
        expected_share_all: Option<bool>,
    ) -> Result<(usize, usize)> {
        self.capture_for(item, expected_share_all, 0)
    }

    /// Captures the picture inside a copied image file. Devices that take files are left out,
    /// because they get the file itself and can paste both.
    pub fn capture_file_picture(
        &self,
        item: &Item,
        expected_share_all: Option<bool>,
    ) -> Result<(usize, usize)> {
        self.capture_for(item, expected_share_all, 4)
    }

    fn capture_for(
        &self,
        item: &Item,
        expected_share_all: Option<bool>,
        without: i64,
    ) -> Result<(usize, usize)> {
        ensure!(
            item.kind.is_clipboard() || item.kind == Kind::File,
            "Only clipboard items sync automatically"
        );
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let settings = read_settings(&tx)?;
        if !settings.sync && settings.keep_history && item.kind.is_clipboard() {
            insert_item(&tx, item, Uuid::now_v7(), Entry::Local, None)?;
            trim_history(&tx)?;
            tx.commit()?;
            return Ok((0, 0));
        }
        if !settings.sync
            || expected_share_all.is_some_and(|mode| mode != settings.share_all)
            || item.kind == Kind::File && !Item::can_broadcast_file(&item.preview)
        {
            return Ok((0, 0));
        }
        let id = Uuid::now_v7();
        if item.kind.is_clipboard() {
            insert_item(&tx, item, id, Entry::Local, None)?;
        }
        let eligible = {
            let mut statement = tx.prepare(
                "SELECT id, name, platform, public_key, address, send_copies, apply_copies, endpoint, online_owner, online_peer, clip_kinds
                 FROM peers WHERE (?1 OR send_copies=1) AND clip_kinds & ?2 AND NOT clip_kinds & ?3
                 ORDER BY name, id",
            )?;
            let kind = match item.kind {
                Kind::Text => 1_i64,
                Kind::Image => 2,
                _ => 4,
            };
            statement
                .query_map(params![settings.share_all, kind, without], read_peer)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let (rows, bytes) = queue_usage(&tx)?;
        let rows_available = OUTBOX_ROWS.saturating_sub(rows);
        let bytes_available = OUTBOX_BYTES.saturating_sub(bytes);
        let (queued, mode) = if settings.share_all {
            let can_broadcast = !eligible.is_empty()
                && rows_available >= eligible.len()
                && bytes_available >= item.data.len();
            if can_broadcast {
                tx.execute(
                    "INSERT INTO clipboard_payloads (id, data) VALUES (?1, ?2)",
                    params![id.to_string(), item.data],
                )?;
            }
            (
                if can_broadcast { eligible.len() } else { 0 },
                SendMode::All,
            )
        } else {
            let limit = rows_available.min(bytes_available / item.data.len().max(1));
            (eligible.len().min(limit), SendMode::Selected)
        };
        for peer in eligible.iter().take(queued) {
            insert_item(&tx, item, id, Entry::Outgoing(peer, mode), None)?;
        }
        trim_history(&tx)?;
        tx.commit()?;
        Ok((queued, eligible.len() - queued))
    }

    pub(crate) fn due(&self) -> Result<Vec<Outgoing>> {
        self.due_for(None)
    }

    pub(crate) fn due_for(&self, account: Option<Uuid>) -> Result<Vec<Outgoing>> {
        let conn = self.db()?;
        // An item the other device keeps refusing steps aside so later items can still go out.
        let mut statement = conn.prepare(&format!(
            "{ELIGIBLE}
            SELECT e.row, e.peer_id, e.attempts, e.kind, e.id FROM eligible e
            WHERE e.retry_at<=?1 AND (?2 IS NOT NULL OR
                e.row = (SELECT min(prev.row) FROM eligible prev WHERE prev.peer_id=e.peer_id
                    AND NOT (prev.attempts>{CONNECTION_ATTEMPTS} AND prev.retry_at>?1)))
            ORDER BY CASE WHEN ?2 IS NOT NULL THEN max(e.retry_at, e.at) ELSE 0 END, e.row
            LIMIT CASE WHEN ?2 IS NULL THEN 64 ELSE 4 END",
        ))?;
        Ok(statement
            .query_map(
                params![now(), account.map(|id| id.to_string())],
                read_outgoing,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The next item to hand over while this LAN peer holds a connection open.
    pub(crate) fn next_for(&self, peer: Uuid) -> Result<Option<Outgoing>> {
        let conn = self.db()?;
        Ok(conn
            .query_row(
                &format!(
                    "{ELIGIBLE}
                    SELECT e.row, e.peer_id, e.attempts, e.kind, e.id FROM eligible e
                    WHERE e.peer_id=?3 AND (e.retry_at<=?1 OR e.attempts<={CONNECTION_ATTEMPTS})
                    ORDER BY e.row LIMIT 1"
                ),
                params![now(), None::<String>, peer.to_string()],
                read_outgoing,
            )
            .optional()?)
    }

    pub(crate) fn outgoing_payload(&self, row: i64) -> Result<Option<(Header, Vec<u8>)>> {
        Ok(self
            .db()?
            .query_row(
                "SELECT a.id, a.kind, a.digest, a.payload, a.preview, a.message_group, a.automatic FROM activity_payloads a
             JOIN peers p ON a.peer_id=p.id CROSS JOIN settings s
             WHERE a.row=?1 AND a.state=1 AND (a.automatic=0 OR (s.sync AND (
                (a.automatic=1 AND p.send_copies) OR (a.automatic=2 AND s.share_all))
                AND p.clip_kinds & (CASE a.kind WHEN 0 THEN 1 WHEN 1 THEN 2 ELSE 4 END)))
             AND (a.conversation_id='' OR EXISTS(SELECT 1 FROM conversations c
                WHERE c.id=a.conversation_id AND c.peer_id=p.id AND c.public_key=p.public_key))",
                [row],
                |row| {
                    let bytes: Vec<u8> = row.get(3)?;
                    let kind = read_kind(row, 1)?;
                    let header = Header {
                        id: parse(row, 0)?,
                        kind,
                        digest: row.get(2)?,
                        size: bytes.len(),
                        file_name: if kind == Kind::File {
                            Some(row.get(4)?)
                        } else {
                            None
                        },
                        message_group: optional_uuid(row, 5)?,
                        clipboard: kind == Kind::File && row.get::<_, i64>(6)? != 0,
                    };
                    Ok((header, bytes))
                },
            )
            .optional()?)
    }

    pub(crate) fn acknowledge(&self, row: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if tx.execute(
            "DELETE FROM activity WHERE row=?1 AND state=1
             AND NOT EXISTS (SELECT 1 FROM visible_activity WHERE row=?1)",
            [row],
        )? != 0
        {
            tx.commit()?;
            return Ok(());
        }
        let conversation: Option<String> = tx.query_row(
            "UPDATE activity SET state=2, last_error=NULL, at=?2
             WHERE row=?1 AND (state=1 OR (state=3 AND conversation_id!='')) RETURNING conversation_id",
            params![row, now()],
            |row| row.get(0),
        ).optional()?;
        match conversation.as_deref() {
            Some("") => trim_history(&tx)?,
            Some(id) => conversation::mark_dirty(&tx, id)?,
            None => {}
        }
        tx.commit()?;
        Ok(())
    }

    /// `refused` means the other side answered and declined, so waiting longer makes sense.
    pub(crate) fn retry_later(
        &self,
        delivery: &Outgoing,
        error: &str,
        refused: bool,
    ) -> Result<()> {
        let limit = if refused { 5 } else { CONNECTION_ATTEMPTS };
        let delay = (2_i64 << delivery.attempts.min(limit)).min(60);
        let attempts = if refused {
            delivery.attempts + 1
        } else {
            (delivery.attempts + 1).min(CONNECTION_ATTEMPTS.max(delivery.attempts))
        };
        self.db()?.execute(
            "UPDATE activity SET attempts=?4, retry_at=?1, last_error=?2 WHERE row=?3 AND state=1",
            params![now() + delay, error, delivery.row, attempts],
        )?;
        Ok(())
    }

    /// Send right away what was only waiting for a connection, to one peer or to all of them.
    pub(crate) fn retry_connections(&self, peer: Option<Uuid>) -> Result<()> {
        self.db()?.execute(
            "UPDATE activity SET retry_at=0 WHERE state=1 AND attempts<=?1 AND retry_at>0
             AND (?2 IS NULL OR peer_id=?2)",
            params![CONNECTION_ATTEMPTS, peer.map(|id| id.to_string())],
        )?;
        Ok(())
    }

    pub fn retry_queued(&self) -> Result<()> {
        self.db()?.execute_batch(
            "UPDATE activity SET retry_at=0, attempts=0 WHERE state=1;
             UPDATE conversation_removals SET retry_at=0 WHERE direction=2 AND pending=1;",
        )?;
        Ok(())
    }

    pub fn retry_message(&self, row: i64) -> Result<()> {
        self.db()?.execute(
            "UPDATE activity SET retry_at=0, attempts=0, last_error=NULL
             WHERE state=1 AND (row=?1 OR (conversation_id, direction, message_group) =
                (SELECT conversation_id, direction, message_group FROM activity WHERE row=?1))",
            [row],
        )?;
        Ok(())
    }

    pub fn cancel(&self, row: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM activity WHERE state=1
             AND (row=?1 OR (conversation_id, direction, message_group) =
                (SELECT conversation_id, direction, message_group FROM activity WHERE row=?1))
             AND NOT EXISTS (
                SELECT 1 FROM peers p JOIN conversation_status status ON status.message_row=activity.row
                WHERE p.id=activity.peer_id AND p.online_owner IS NOT NULL AND status.dispatched=1
             )",
            [row],
        )?;
        trim_history(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn unsend(&self, row: i64, for_all: bool) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        conversation::removal::unsend(&tx, row, for_all)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn already_received(&self, peer: &Peer, header: &Header) -> Result<bool> {
        let db = self.db()?;
        check_receipt(&db, peer, header)
    }

    pub(crate) fn record_incoming(
        &self,
        peer: &Peer,
        header: &Header,
        item: &Item,
    ) -> Result<Option<i64>> {
        ensure!(
            item.digest == header.digest
                && item.kind == header.kind
                && item.data.len() == header.size
                && (item.kind != Kind::File
                    || header.file_name.as_deref() == Some(item.preview.as_str())),
            "Payload did not match the transfer offer"
        );
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let id = peer.device.id;
        let peer = read_peer_by_id(&tx, id)?
            .filter(|saved| saved.public_key == peer.public_key)
            .context("Device is no longer paired")?;
        if check_receipt(&tx, &peer, header)? {
            return Ok(None);
        }
        let row = insert_item(
            &tx,
            item,
            header.id,
            Entry::Incoming(&peer),
            header.message_group,
        )?;
        if !item.kind.is_conversation() {
            tx.execute(
                "INSERT INTO receipts (peer_id, id, digest) VALUES (?1, ?2, ?3)",
                params![id.to_string(), header.id.to_string(), header.digest],
            )?;
            tx.execute("DELETE FROM receipts WHERE rowid IN (SELECT rowid FROM receipts ORDER BY rowid DESC LIMIT -1 OFFSET 20000)", [])?;
            trim_history(&tx)?;
        }
        tx.commit()?;
        Ok(Some(row))
    }

    pub fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT row, direction, kind, preview, peer_name, at, payload_size, state, last_error, peer_id, applied
             FROM activity_payloads WHERE conversation_id='' AND state!=3 ORDER BY at DESC, row DESC LIMIT ?1",
        )?;
        Ok(query
            .query_map([limit.min(RETAIN_ROWS + OUTBOX_ROWS) as i64], |row| {
                Ok(HistoryEntry {
                    row: row.get(0)?,
                    direction: match row.get::<_, i64>(1)? {
                        0 => Direction::Local,
                        1 => Direction::Incoming,
                        _ => Direction::Outgoing,
                    },
                    kind: read_kind(row, 2)?,
                    preview: row.get(3)?,
                    peer: row.get::<_, String>(9)?.parse().ok(),
                    peer_name: row.get(4)?,
                    at: row.get(5)?,
                    size: row.get::<_, i64>(6)? as usize,
                    state: read_state(row, 7)?,
                    last_error: row.get(8)?,
                    applied: row.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Notes that a received copy is on this device's clipboard, to tell the device it came from.
    pub fn mark_applied(&self, row: i64) -> Result<()> {
        self.db()?.execute(
            "INSERT OR IGNORE INTO applied_reports (peer_id, id)
             SELECT a.peer_id, a.id FROM activity a JOIN peers p ON p.id=a.peer_id
             WHERE a.row=?1 AND a.direction=1",
            [row],
        )?;
        Ok(())
    }

    pub(crate) fn pending_applied(&self, peer: Uuid) -> Result<Vec<Uuid>> {
        let db = self.db()?;
        let mut query =
            db.prepare("SELECT id FROM applied_reports WHERE peer_id=?1 ORDER BY id DESC LIMIT 8")?;
        Ok(query
            .query_map([peer.to_string()], |row| parse(row, 0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn acknowledge_applied(&self, peer: Uuid, ids: &[Uuid]) -> Result<()> {
        let db = self.db()?;
        for id in ids {
            db.execute(
                "DELETE FROM applied_reports WHERE peer_id=?1 AND id=?2",
                params![peer.to_string(), id.to_string()],
            )?;
        }
        Ok(())
    }

    /// Records which of this device's copies the peer put on its clipboard.
    pub(crate) fn receive_applied(&self, peer: Uuid, ids: &[Uuid]) -> Result<bool> {
        let db = self.db()?;
        let mut changed = false;
        for id in ids.iter().take(64) {
            changed |= db.execute(
                "UPDATE activity SET applied=1
                 WHERE id=?1 AND peer_id=?2 AND direction=2 AND automatic!=0 AND applied=0",
                params![id.to_string(), peer.to_string()],
            )? != 0;
        }
        Ok(changed)
    }

    /// The latest automatic copy from this device and what became of it on each other one.
    pub fn last_copy(&self) -> Result<Option<LastCopy>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT id, peer_name, preview, state, applied FROM activity
             WHERE direction=2 AND automatic!=0 AND state IN (1, 2) ORDER BY id DESC LIMIT 128",
        )?;
        let mut rows = query.query([])?;
        let mut last: Option<LastCopy> = None;
        while let Some(row) = rows.next()? {
            let id: Uuid = parse(row, 0)?;
            let at = id.get_timestamp().map_or(0, |time| time.to_unix().0 as i64);
            let copy = last.get_or_insert(LastCopy {
                preview: row.get(2)?,
                at,
                devices: Vec::new(),
            });
            // An image file goes out as a file to some devices and as a picture to others.
            if copy.at - at > 3 {
                break;
            }
            let name: String = row.get(1)?;
            if !copy.devices.iter().any(|device| device.name == name) {
                copy.devices.push(CopyDevice {
                    name,
                    delivered: read_state(row, 3)? == TransferState::Delivered,
                    applied: row.get(4)?,
                });
            }
        }
        if let Some(copy) = &mut last {
            copy.devices
                .sort_by_cached_key(|device| device.name.to_lowercase());
        }
        Ok(last)
    }

    pub fn item(&self, row: i64) -> Result<Item> {
        self.db()?
            .query_row(
                "SELECT kind, payload, digest, preview FROM activity_payloads
                 WHERE row IN (SELECT row FROM visible_activity WHERE row=?1)",
                [row],
                |row| {
                    Ok(Item {
                        kind: read_kind(row, 0)?,
                        data: row.get(1)?,
                        digest: row.get(2)?,
                        preview: row.get(3)?,
                    })
                },
            )
            .optional()?
            .context("This item is no longer in history")
    }

    pub fn clear_history(&self) -> Result<()> {
        self.db()?.execute(
            "DELETE FROM activity WHERE conversation_id='' AND state!=1",
            [],
        )?;
        Ok(())
    }

    pub fn received_media_sources(&self) -> Result<Vec<(Uuid, String)>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "WITH sources AS (
                SELECT a.peer_id AS id, coalesce(p.name, max(a.peer_name)) AS name
                FROM activity a LEFT JOIN peers p ON p.id=a.peer_id
                WHERE a.direction=1 AND a.kind IN (1, 4) AND a.peer_id!=''
                GROUP BY a.peer_id
             )
             SELECT id, CASE WHEN count(*) OVER (PARTITION BY name)=1 THEN name
                 ELSE name || ' (' || substr(id, 1, 8) || ')' END
             FROM sources ORDER BY name COLLATE NOCASE, id",
        )?;
        Ok(query
            .query_map([], |row| Ok((parse(row, 0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_received_media(&self, peer: Uuid) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let peer = peer.to_string();
        tx.execute(
            "INSERT INTO deleted_media_receipts (peer_id, id, conversation_id, kind, digest, size, file_name)
             SELECT peer_id, id, conversation_id, kind, digest, length(data),
                 CASE WHEN kind=4 THEN preview END
             FROM activity WHERE peer_id=?1 AND direction=1 AND kind IN (1, 4)",
            [&peer],
        )?;
        tx.execute(
            "UPDATE conversations SET dirty=1 WHERE id IN (
                SELECT conversation_id FROM activity WHERE peer_id=?1 AND direction=1 AND kind=4
             )",
            [&peer],
        )?;
        tx.execute(
            "DELETE FROM activity WHERE peer_id=?1 AND direction=1 AND kind IN (1, 4)",
            [&peer],
        )?;
        tx.commit()?;
        conversation::flush(&db, &self.directory).context(
            "Received files and images were deleted. A local conversation archive still needs to be updated.",
        )
    }

    pub fn conversation(&self, id: Uuid, limit: usize) -> Result<Vec<ConversationEntry>> {
        let db = self.db()?;
        let peer = read_peer_by_id(&db, id)?.context("Device is no longer paired")?;
        conversation::messages(&db, &peer, limit)
    }

    pub fn conversation_summaries(&self) -> Result<Vec<ConversationSummary>> {
        let db = self.db()?;
        conversation::summaries(&db)
    }

    pub fn mark_seen(&self, rows: &[i64]) -> Result<bool> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let changed = conversation::mark_seen(&tx, rows)?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn mark_reactions_seen(&self, peer: Uuid) -> Result<bool> {
        Ok(self.db()?.execute(
            "UPDATE conversation_status SET unread_reaction_at=NULL
             WHERE unread_reaction_at IS NOT NULL AND message_row IN (
                 SELECT a.row FROM activity a JOIN conversations c ON c.id=a.conversation_id
                 JOIN peers p ON p.id=c.peer_id AND p.public_key=c.public_key WHERE p.id=?1
             )",
            [peer.to_string()],
        )? != 0)
    }

    pub fn react(&self, row: i64, emoji: &str) -> Result<()> {
        let db = self.db()?;
        conversation::react(&db, row, emoji)
    }

    pub(crate) fn mark_dispatched(&self, row: i64) -> Result<bool> {
        let db = self.db()?;
        conversation::mark_dispatched(&db, row)
    }

    pub(crate) fn await_online_receipt(&self, row: i64) -> Result<bool> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let waiting = tx.execute(
            "UPDATE activity SET retry_at=?2, attempts=0, last_error=NULL WHERE row=?1 AND state=1",
            params![row, now() + 6],
        )?;
        let changed = waiting != 0 && conversation::mark_dispatched(&tx, row)?;
        tx.commit()?;
        Ok(changed)
    }

    pub(crate) fn is_queued_online(
        &self,
        account: Uuid,
        peer: Uuid,
        message: Uuid,
    ) -> Result<bool> {
        Ok(self.db()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM activity a JOIN peers p ON p.id=a.peer_id
                WHERE a.state=1 AND p.online_owner=?1 AND a.peer_id=?2 AND a.id=?3
            )",
            params![account.to_string(), peer.to_string(), message.to_string()],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn pending_updates(&self, peer: &Peer) -> Result<Vec<conversation::Update>> {
        let db = self.db()?;
        conversation::pending_updates(&db, peer)
    }

    pub(crate) fn pending_removals(
        &self,
        peer: &Peer,
    ) -> Result<Vec<conversation::removal::Removal>> {
        let db = self.db()?;
        conversation::removal::pending(&db, peer)
    }

    pub(crate) fn acknowledge_removals(
        &self,
        peer: &Peer,
        removals: &[conversation::removal::Removal],
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        conversation::removal::acknowledge(&tx, peer, removals)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn receive_removals(
        &self,
        peer: &Peer,
        removals: &[conversation::removal::Removal],
    ) -> Result<bool> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let changed = conversation::removal::receive(&tx, peer, removals)?;
        tx.commit()?;
        Ok(changed)
    }

    pub(crate) fn claim_online_removal(
        &self,
        peer: &Peer,
        removal: conversation::removal::Removal,
    ) -> Result<bool> {
        let db = self.db()?;
        conversation::removal::claim_online(&db, peer, removal)
    }

    pub(crate) fn acknowledge_updates(
        &self,
        peer: &Peer,
        updates: &[conversation::Update],
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        conversation::acknowledge_updates(&tx, peer, updates)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn receive_updates(
        &self,
        peer: &Peer,
        updates: &[conversation::Update],
    ) -> Result<bool> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let changed = conversation::receive_updates(&tx, peer, updates)?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn conversation_archive(&self, id: Uuid) -> Result<Option<PathBuf>> {
        let db = self.db()?;
        let peer = read_peer_by_id(&db, id)?.context("Device is no longer paired")?;
        conversation::archive(&db, &self.directory, &peer)
    }

    pub fn backup_conversation(&self, id: Uuid, destination: &Path) -> Result<PathBuf> {
        let (peer, entries) = {
            let db = self.db()?;
            let peer = read_peer_by_id(&db, id)?.context("Device is no longer paired")?;
            let entries = conversation::backup::snapshot(&db, &peer)?;
            (peer.device, entries)
        };
        conversation::backup::write(destination, &self.device()?, &peer, entries, |row| {
            self.item(row)
        })
    }

    pub(crate) fn flush_archives(&self) -> Result<()> {
        let db = self.db()?;
        conversation::flush(&db, &self.directory)
    }

    pub fn stats(&self) -> Result<Stats> {
        Ok(self.db()?.query_row(
            "SELECT count(DISTINCT id) FILTER (WHERE kind IN (0, 1)),
             count(*) FILTER (WHERE state=2), count(*) FILTER (WHERE direction=1),
             count(*) FILTER (WHERE state=1) FROM visible_activity",
            [],
            |row| {
                Ok(Stats {
                    clips: row.get::<_, i64>(0)? as u64,
                    sent: row.get::<_, i64>(1)? as u64,
                    received: row.get::<_, i64>(2)? as u64,
                    queued: row.get::<_, i64>(3)? as u64,
                })
            },
        )?)
    }
}

pub(crate) fn parse<T: std::str::FromStr>(row: &Row<'_>, index: usize) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, String>(index)?.parse().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
    })
}

pub(crate) fn optional_uuid(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Uuid>> {
    let value: Option<String> = row.get(index)?;
    value
        .map(|value| {
            value.parse().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
            })
        })
        .transpose()
}

fn read_outgoing(row: &Row<'_>) -> rusqlite::Result<Outgoing> {
    Ok(Outgoing {
        row: row.get(0)?,
        peer: parse(row, 1)?,
        attempts: row.get(2)?,
        kind: read_kind(row, 3)?,
        id: parse(row, 4)?,
    })
}

pub(crate) fn read_kind(row: &Row<'_>, index: usize) -> rusqlite::Result<Kind> {
    match row.get(index)? {
        0 => Ok(Kind::Text),
        1 => Ok(Kind::Image),
        2 => Ok(Kind::Message),
        3 => Ok(Kind::Chat),
        4 => Ok(Kind::File),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(crate) fn read_state(row: &Row<'_>, index: usize) -> rusqlite::Result<TransferState> {
    Ok(match row.get::<_, i64>(index)? {
        1 => TransferState::Queued,
        2 => TransferState::Delivered,
        3 => TransferState::Cancelled,
        _ => TransferState::Saved,
    })
}

fn read_peer(row: &Row<'_>) -> rusqlite::Result<Peer> {
    Ok(Peer {
        device: Device {
            id: parse(row, 0)?,
            name: row.get(1)?,
            platform: row.get(2)?,
        },
        public_key: row.get(3)?,
        address: parse(row, 4)?,
        send_copies: row.get(5)?,
        apply_copies: row.get(6)?,
        endpoint: row.get(7)?,
        online: optional_uuid(row, 8)?.zip(optional_uuid(row, 9)?),
        clips: ClipKinds::from_bits(row.get(10)?),
    })
}

fn check_peer_key(conn: &Connection, id: Uuid, key: &[u8; 32]) -> Result<()> {
    let conflicting: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM peers
         WHERE (id=?1 AND public_key != ?2) OR (id != ?1 AND public_key=?2))",
        params![id.to_string(), key],
        |row| row.get(0),
    )?;
    ensure!(
        !conflicting,
        "A saved device uses a different identity. Remove it before pairing again."
    );
    Ok(())
}

fn read_peer_by_id(conn: &Connection, id: Uuid) -> rusqlite::Result<Option<Peer>> {
    conn.query_row(
        "SELECT id, name, platform, public_key, address, send_copies, apply_copies, endpoint, online_owner, online_peer, clip_kinds FROM peers WHERE id=?1",
        [id.to_string()], read_peer,
    ).optional()
}

enum Entry<'a> {
    Local,
    Incoming(&'a Peer),
    Outgoing(&'a Peer, SendMode),
}

#[derive(Clone, Copy)]
enum SendMode {
    Manual = 0,
    Selected = 1,
    All = 2,
}

fn read_settings(db: &Connection) -> rusqlite::Result<Settings> {
    db.query_row(
        "SELECT sync, notifications, close_to_tray, share_all, auto_update,
            quick_panel, keep_history, auto_paste, paused_until, reduce_motion FROM settings",
        [],
        |row| {
            Ok(Settings {
                sync: row.get(0)?,
                notifications: row.get(1)?,
                close_to_tray: row.get(2)?,
                share_all: row.get(3)?,
                auto_update: row.get(4)?,
                quick_panel: row.get(5)?,
                keep_history: row.get(6)?,
                auto_paste: row.get(7)?,
                paused_until: row.get(8)?,
                reduce_motion: row.get(9)?,
            })
        },
    )
}

fn insert_item(
    tx: &Transaction<'_>,
    item: &Item,
    id: Uuid,
    entry: Entry<'_>,
    group: Option<Uuid>,
) -> Result<i64> {
    let (direction, state, peer, mode) = match entry {
        Entry::Local => (0, 0, None, SendMode::Manual),
        Entry::Incoming(peer) => (1, 0, Some(peer), SendMode::Manual),
        Entry::Outgoing(peer, mode) => (2, 1, Some(peer), mode),
    };
    // An all-device copy shares one encrypted blob across the per-peer delivery rows.
    let data = if matches!(mode, SendMode::All) {
        &[][..]
    } else {
        &item.data
    };
    let kind = match item.kind {
        Kind::Text => 0,
        Kind::Image => 1,
        Kind::Message => 2,
        Kind::Chat => 3,
        Kind::File => 4,
    };
    let conversation = if item.kind.is_conversation() {
        let peer = peer.context("Conversations require a paired device")?;
        let conversation = conversation::register(tx, peer)?;
        if direction == 1 {
            conversation::mark_dirty(tx, &conversation)?;
        }
        conversation
    } else {
        String::new()
    };
    let group = group.map(|id| id.to_string());
    if direction == 1
        && let Some(group) = &group
    {
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM activity WHERE conversation_id=?1 AND direction=1
             AND coalesce(message_group, id)=?2 AND message_group IS NOT NULL",
            params![conversation, group],
            |row| row.get(0),
        )?;
        ensure!(
            count < MESSAGE_PARTS as i64,
            "Conversation message has too many parts"
        );
    }
    tx.execute(
        "INSERT INTO activity (id, peer_id, peer_name, direction, kind, preview, data, digest, at, state, automatic, conversation_id, message_group)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            id.to_string(), peer.map(|peer| peer.device.id.to_string()).unwrap_or_default(),
            peer.map_or("", |peer| peer.device.name.as_str()), direction, kind, item.preview,
            data, item.digest, now(), state, mode as i64, conversation, group,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn queue_usage(conn: &Connection) -> Result<(usize, usize)> {
    Ok(conn.query_row(
        "SELECT count(*), coalesce(sum(length(data)), 0) + (
             SELECT coalesce(sum(length(data)), 0) FROM clipboard_payloads shared
             WHERE EXISTS (SELECT 1 FROM activity WHERE automatic=2 AND id=shared.id AND state=1)
         ) FROM activity WHERE state=1",
        [],
        |row| {
            Ok((
                row.get::<_, i64>(0)? as usize,
                row.get::<_, i64>(1)? as usize,
            ))
        },
    )?)
}

fn check_receipt(conn: &Connection, peer: &Peer, header: &Header) -> Result<bool> {
    let peer_id = peer.device.id.to_string();
    let id = header.id.to_string();
    if header.kind.is_conversation() {
        if conversation::removal::was_removed(conn, peer, header)?
            || conversation::already_received(conn, peer, header)?
        {
            return Ok(true);
        }
    } else if let Some(digest) = conn
        .query_row(
            "SELECT digest FROM receipts WHERE peer_id=?1 AND id=?2",
            params![peer_id, id],
            |row| row.get::<_, [u8; 32]>(0),
        )
        .optional()?
    {
        ensure!(
            digest == header.digest,
            "Transfer ID was already used with different data"
        );
        return Ok(true);
    }
    let deleted = conn
        .query_row(
            "SELECT d.digest, d.kind, d.size, d.file_name
             FROM deleted_media_receipts d LEFT JOIN conversations c ON c.id=d.conversation_id
             WHERE d.peer_id=?1 AND d.id=?2 AND (d.conversation_id='' OR c.public_key=?3)
             ORDER BY ((d.conversation_id!='')=?4) DESC LIMIT 1",
            params![peer_id, id, peer.public_key, header.kind.is_conversation()],
            |row| {
                Ok((
                    row.get::<_, [u8; 32]>(0)?,
                    read_kind(row, 1)?,
                    row.get::<_, i64>(2)? as usize,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((digest, kind, size, name)) = deleted else {
        return Ok(false);
    };
    ensure!(
        digest == header.digest
            && kind == header.kind
            && size == header.size
            && name.as_deref() == header.file_name.as_deref(),
        "Transfer ID was already used with different data"
    );
    Ok(true)
}

fn trim_history(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM activity WHERE row IN (
            SELECT row FROM (
                SELECT row, row_number() OVER (ORDER BY at DESC, row DESC) AS position,
                    sum(payload_size) OVER (ORDER BY at DESC, row DESC) AS bytes
                FROM activity_payloads WHERE conversation_id='' AND state != 1 AND pinned=0
            ) WHERE position > ?1 OR bytes > ?2
        )",
        params![RETAIN_ROWS as i64, RETAIN_BYTES as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_keys_addresses_and_history_into_the_encrypted_cache() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let path = profile.path().join("n4tsuclip.sqlite3");
        let local = Uuid::new_v4();
        let peer = Uuid::new_v4();
        let endpoint = "192.168.237.172:47473";
        let hostname = "test-peer.tailnet.ts.net:47890";
        let message = "Legacy clipboard message with a private value";
        let private = [0xa7u8; 32];
        {
            let legacy = storage::connect(&path)?;
            legacy.execute_batch(
                &SCHEMA
                    .replace(",\n    message_group TEXT", "")
                    .replace(",\n    conversation_id TEXT NOT NULL DEFAULT ''", "")
                    .replace(",\n    endpoint TEXT", "")
                    .replace(",\n    share_all INTEGER NOT NULL DEFAULT 0", ""),
            )?;
            legacy.execute(
                "INSERT INTO identity VALUES (1, ?1, 'Legacy', ?2)",
                params![local.to_string(), private],
            )?;
            legacy.execute(
                "INSERT INTO peers (id, name, platform, public_key, address) VALUES (?1, 'Peer', 'linux', ?2, ?3)",
                params![peer.to_string(), [0xb3u8; 32], endpoint],
            )?;
            legacy.execute(
                "INSERT INTO activity (id, direction, kind, preview, data, digest, at)
                 VALUES (?1, 0, 0, ?2, ?3, ?4, 0)",
                params![
                    Uuid::now_v7().to_string(),
                    message,
                    message.as_bytes(),
                    blake3::hash(message.as_bytes()).as_bytes()
                ],
            )?;
        }

        assert!(std::fs::read(&path)?.starts_with(b"SQLite format 3\0"));
        let key = [0xc8; 32];
        let store = Store::open(profile.path(), "New name", &key)?;
        assert_eq!(store.device()?.id, local);
        assert_eq!(store.private_key()?, private);
        assert!(!store.settings()?.share_all);
        assert_eq!(store.peers()?[0].address.to_string(), endpoint);
        assert_eq!(store.history(10)?[0].preview, message);
        let old_peer = &store.peers()?[0];
        assert!(old_peer.endpoint.is_none());
        store.trust(
            &old_peer.device,
            &old_peer.public_key,
            old_peer.address,
            Some(&crate::parse_endpoint(hostname)?),
        )?;
        store.note_address(old_peer, "[fd7a:115c:a1e0::1]:47890".parse()?)?;
        store.record_check(&Check {
            target: endpoint.to_owned(),
            message: format!("Reached {endpoint}"),
            success: true,
            at: now(),
        })?;
        for filename in std::fs::read_dir(profile.path())? {
            let disk = std::fs::read(filename?.path())?;
            for secret in [
                endpoint.as_bytes(),
                hostname.as_bytes(),
                message.as_bytes(),
                &private,
            ] {
                assert!(!disk.windows(secret.len()).any(|window| window == secret));
            }
        }
        drop(store);

        assert!(crate::has_encrypted_cache(profile.path())?);
        assert!(Store::open(profile.path(), "Wrong key", &[0x03; 32]).is_err());
        let reopened = Store::open(profile.path(), "Unused", &key)?;
        assert_eq!(reopened.device()?.id, local);
        assert_eq!(reopened.recent_checks()?[0].target, endpoint);
        assert_eq!(reopened.peers()?[0].endpoint.as_deref(), Some(hostname));
        assert_eq!(
            reopened.peers()?[0].address.to_string(),
            "[fd7a:115c:a1e0::1]:47890"
        );
        Ok(())
    }

    #[test]
    fn all_device_transfers_share_one_payload_and_pause_with_the_switch() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path(), "Sender", &[7; 32])?;
        for index in 1..=3 {
            let device = Device {
                id: Uuid::new_v4(),
                name: format!("Peer {index}"),
                platform: "linux".into(),
            };
            store.trust(&device, &[index; 32], "127.0.0.1:47473".parse()?, None)?;
        }
        let settings = Settings {
            sync: true,
            share_all: true,
            ..store.settings()?
        };
        store.set_settings(settings)?;
        let item = Item::text(Kind::Text, "A single shared payload")?;
        assert_eq!(store.capture_if_mode(&item, Some(false))?, (0, 0));
        assert_eq!(store.capture(&item)?, (3, 0));
        {
            let db = store.db()?;
            assert_eq!(queue_usage(&db)?, (3, item.data.len()));
        }
        let due = store.due()?;
        assert_eq!(due.len(), 3);
        store.set_settings(Settings {
            share_all: false,
            ..settings
        })?;
        assert!(store.due()?.is_empty());
        assert!(store.outgoing_payload(due[0].row)?.is_none());
        store.clear_history()?;
        store.set_settings(settings)?;
        for delivery in due {
            assert_eq!(store.outgoing_payload(delivery.row)?.unwrap().1, item.data);
            store.cancel(delivery.row)?;
        }
        store.clear_history()?;
        let db = store.db()?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM clipboard_payloads", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn online_outbox_polls_later_rows_while_waiting_for_receipts() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path(), "Sender", &[7; 32])?;
        let account = Uuid::new_v4();
        let peer = Device {
            id: Uuid::new_v4(),
            name: "Peer".into(),
            platform: "linux".into(),
        };
        store.trust_online(&peer, &[8; 32], account, Uuid::new_v4())?;
        let item = Item::text(Kind::Chat, "Queued online")?;
        for _ in 0..4 {
            store.queue(peer.id, &item)?;
        }
        let last = store.queue(peer.id, &item)?;
        let first_batch = store.due_for(Some(account))?;
        assert_eq!(first_batch.len(), 4);
        for delivery in first_batch {
            assert!(store.await_online_receipt(delivery.row)?);
        }
        let next_batch = store.due_for(Some(account))?;
        assert_eq!(next_batch.len(), 1);
        assert_eq!(next_batch[0].row, last);
        Ok(())
    }

    #[test]
    fn a_retried_acknowledged_transfer_does_not_recreate_history() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path(), "Receiver", &[7; 32])?;
        let sender = Device {
            id: Uuid::new_v4(),
            name: "Sender".into(),
            platform: "linux".into(),
        };
        let key: [u8; 32] = noise_builder()?
            .generate_keypair()?
            .public
            .try_into()
            .map_err(|_| anyhow::anyhow!("Unexpected Noise key size"))?;
        store.trust(&sender, &key, "127.0.0.1:47473".parse()?, None)?;
        let peer = store.authenticate(sender.id, &key)?;
        let item = Item::text(Kind::Message, "A transfer with a lost acknowledgment")?;
        let mut header = Header {
            id: Uuid::now_v7(),
            kind: Kind::Message,
            size: item.data.len(),
            digest: item.digest,
            file_name: None,
            message_group: None,
            clipboard: false,
        };

        assert!(store.record_incoming(&peer, &header, &item)?.is_some());
        assert!(store.record_incoming(&peer, &header, &item)?.is_none());
        assert_eq!(store.history(10)?.len(), 1);

        store.clear_history()?;
        assert!(store.already_received(&peer, &header)?);
        assert!(store.history(10)?.is_empty());
        header.digest[0] ^= 1;
        assert!(store.already_received(&peer, &header).is_err());
        Ok(())
    }

    #[test]
    fn deleting_received_media_preserves_receipts_and_other_data() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache_key = [7; 32];
        let store = Store::open(directory.path(), "Receiver", &cache_key)?;
        let trust = |name: &str, key: [u8; 32]| -> Result<Peer> {
            let device = Device {
                id: Uuid::new_v4(),
                name: name.into(),
                platform: "linux".into(),
            };
            store.trust(&device, &key, "127.0.0.1:47473".parse()?, None)?;
            store.authenticate(device.id, &key)
        };
        let sender = trust("Sender", [8; 32])?;
        let other = trust("Other", [9; 32])?;
        let header = |item: &Item, message_group| Header {
            id: Uuid::now_v7(),
            kind: item.kind,
            size: item.data.len(),
            digest: item.digest,
            file_name: item.file_name().map(str::to_owned),
            message_group,
            clipboard: false,
        };
        let file = Item::file("attachment.txt", b"file contents".to_vec())?;
        let text = Item::text(Kind::Chat, "Text in the same message")?;
        let group = Some(Uuid::now_v7());
        let mut file_header = header(&file, group);
        let file_row = store
            .record_incoming(&sender, &file_header, &file)?
            .unwrap();
        let other_row = store.record_incoming(&other, &file_header, &file)?.unwrap();
        let text_row = store
            .record_incoming(&sender, &header(&text, group), &text)?
            .unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1).write_to(&mut png, image::ImageFormat::Png)?;
        let image = Item::png(png.into_inner())?;
        let image_header = header(&image, None);
        let image_row = store
            .record_incoming(&sender, &image_header, &image)?
            .unwrap();
        let sent_file = store.queue(sender.device.id, &file)?;
        let sent_image = store.queue(sender.device.id, &image)?;
        store.acknowledge(sent_file)?;
        assert!(store.mark_seen(&[file_row, text_row, other_row])?);
        store.flush_archives()?;
        let archive = store.conversation_archive(sender.device.id)?.unwrap();
        let other_archive = store.conversation_archive(other.device.id)?.unwrap();
        let original_archive = std::fs::read(&archive)?;
        let original_other_archive = std::fs::read(&other_archive)?;
        let export = tempfile::tempdir()?;
        let backup = store.backup_conversation(sender.device.id, export.path())?;
        let manifest = std::fs::read(backup.join("conversation.json"))?;
        // An image receipt can age out before its activity row is removed.
        store.db()?.execute("DELETE FROM receipts", [])?;

        store.delete_received_media(sender.device.id)?;
        store.delete_received_media(sender.device.id)?;
        assert!(store.item(file_row).is_err());
        assert!(store.item(image_row).is_err());
        for row in [text_row, sent_file, sent_image, other_row] {
            assert!(store.item(row).is_ok());
        }
        store.forget(other.device.id)?;
        assert_eq!(
            store.received_media_sources()?,
            [(other.device.id, other.device.name.clone())]
        );
        assert_eq!(
            store.conversation_archive(sender.device.id)?,
            Some(archive.clone())
        );
        assert_ne!(std::fs::read(archive)?, original_archive);
        assert_eq!(std::fs::read(other_archive)?, original_other_archive);
        assert_eq!(std::fs::read(backup.join("conversation.json"))?, manifest);
        {
            let db = store.db()?;
            let mut query =
                db.prepare("SELECT message_row FROM conversation_status ORDER BY message_row")?;
            let status_rows = query
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(status_rows, [other_row, text_row]);
        }

        drop(store);
        let store = Store::open(directory.path(), "Receiver", &cache_key)?;
        assert!(store.already_received(&sender, &file_header)?);
        assert!(
            store
                .record_incoming(&sender, &file_header, &file)?
                .is_none()
        );
        assert!(store.already_received(&sender, &image_header)?);
        assert!(
            store
                .record_incoming(&sender, &image_header, &image)?
                .is_none()
        );
        assert!(!store.already_received(&other, &image_header)?);
        file_header.file_name = Some("different.txt".into());
        assert!(store.already_received(&sender, &file_header).is_err());
        file_header.file_name = Some("attachment.txt".into());
        file_header.digest[0] ^= 1;
        assert!(store.already_received(&sender, &file_header).is_err());
        assert!(store.item(file_row).is_err());
        assert!(store.item(image_row).is_err());
        Ok(())
    }

    #[test]
    fn retry_and_cancel_stay_within_one_composed_message() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = Store::open(profile.path(), "Sender", &[7; 32])?;
        let peer = Device {
            id: Uuid::new_v4(),
            name: "Peer".into(),
            platform: "linux".into(),
        };
        let key: [u8; 32] = noise_builder()?
            .generate_keypair()?
            .public
            .try_into()
            .map_err(|_| anyhow::anyhow!("Unexpected Noise key size"))?;
        store.trust(&peer, &key, "127.0.0.1:47473".parse()?, None)?;
        let text = Item::text(Kind::Chat, "With attachment")?;
        let attachment = Item::file("note.txt", b"file content".to_vec())?;
        let grouped = store.queue_items(peer.id, &[&text, &attachment])?;
        let standalone = store.queue(peer.id, &Item::text(Kind::Chat, "Another message")?)?;
        store.db()?.execute(
            "UPDATE activity SET retry_at=?1 WHERE state=1",
            [now() + 60],
        )?;
        assert!(store.due()?.is_empty());
        store.retry_message(grouped)?;
        assert_eq!(store.due()?.len(), 1);
        let group_rows = store.conversation(peer.id, 3)?;
        store.cancel(group_rows[0].row)?;
        for part in &group_rows[..2] {
            assert!(store.item(part.row).is_err());
            assert!(!store.mark_dispatched(part.row)?);
            store.acknowledge(part.row)?;
        }
        let entries = store.conversation(peer.id, 3)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].row, standalone);
        assert_eq!(entries[0].state, TransferState::Queued);
        assert!(store.due()?.is_empty());

        let grouped = store.queue_items(peer.id, &[&text, &attachment])?;
        let delivered = store.conversation(peer.id, 1)?[0].row;
        store.acknowledge(delivered)?;
        store.cancel(grouped)?;
        let entries = store.conversation(peer.id, 1)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].row, delivered);
        assert_eq!(entries[0].state, TransferState::Delivered);

        let legacy = store.queue(peer.id, &Item::text(Kind::Chat, "Old cancelled message")?)?;
        store
            .db()?
            .execute("UPDATE activity SET state=3 WHERE row=?1", [legacy])?;
        assert_eq!(store.conversation(peer.id, 1)?[0].row, delivered);
        assert_eq!(
            store.conversation_summaries()?[0].preview,
            "With attachment"
        );
        let backup = store.backup_conversation(peer.id, profile.path())?;
        let backup = std::fs::read_to_string(backup.join("conversation.json"))?;
        assert!(!backup.contains("Old cancelled message"));
        assert!(!backup.contains("note.txt"));
        Ok(())
    }

    #[test]
    fn unread_reactions_clear_on_view_without_rearming_on_repeat_updates() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let key = [7; 32];
        let store = Store::open(profile.path(), "Sender", &key)?;
        let device = Device {
            id: Uuid::new_v4(),
            name: "Peer".into(),
            platform: "linux".into(),
        };
        store.trust(&device, &[8; 32], "127.0.0.1:47473".parse()?, None)?;
        let peer = store.peer(device.id)?.context("Missing peer")?;
        let row = store.queue(device.id, &Item::text(Kind::Chat, "Hello")?)?;
        let (header, _) = store.outgoing_payload(row)?.context("Missing message")?;
        store.acknowledge(row)?;
        let update = |revision, seen, reaction: Option<&str>| -> Result<conversation::Update> {
            Ok(serde_json::from_value(serde_json::json!({
                "id": header.id,
                "outgoing": false,
                "revision": revision,
                "seen": seen,
                "reaction": reaction,
            }))?)
        };
        assert!(store.receive_updates(&peer, &[update(1, false, None)?])?);
        assert!(!store.conversation_summaries()?[0].unread);
        let reaction = update(2, false, Some("😆"))?;
        assert!(store.receive_updates(&peer, std::slice::from_ref(&reaction))?);
        drop(store);

        let store = Store::open(profile.path(), "Sender", &key)?;
        let summary = store.conversation_summaries()?.remove(0);
        assert!(summary.unread);
        assert_eq!(summary.preview, "Reacted 😆 to your message");
        assert!(summary.unread_reaction);
        assert!(store.mark_reactions_seen(device.id)?);
        assert!(!store.conversation_summaries()?[0].unread);
        assert!(!store.receive_updates(&peer, &[reaction])?);
        assert!(store.receive_updates(&peer, &[update(3, true, Some("😆"))?])?);
        assert!(!store.conversation_summaries()?[0].unread);
        assert!(store.receive_updates(&peer, &[update(4, true, Some("👍"))?])?);
        assert!(store.conversation_summaries()?[0].unread);
        assert!(store.receive_updates(&peer, &[update(5, true, None)?])?);
        assert!(!store.conversation_summaries()?[0].unread);

        let incoming = Item::text(Kind::Chat, "New message")?;
        let header = Header {
            id: Uuid::now_v7(),
            kind: Kind::Chat,
            size: incoming.data().len(),
            digest: incoming.digest,
            file_name: None,
            message_group: None,
            clipboard: false,
        };
        let received = store
            .record_incoming(&peer, &header, &incoming)?
            .context("Missing received row")?;
        assert!(store.conversation_summaries()?[0].unread);
        assert!(store.mark_seen(&[received])?);
        assert!(!store.conversation_summaries()?[0].unread);
        Ok(())
    }
}
