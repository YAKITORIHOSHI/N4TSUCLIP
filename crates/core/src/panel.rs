//! What the quick panel reads and remembers.

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension as _, params};

use crate::{
    model::{Kind, PanelClip, Pick, PickKind, now},
    store::Store,
};

const PREVIEW_CHARS: i64 = 400;
const MAX_PINNED: i64 = 50;
const RECENT_PICKS: i64 = 60;
/// Copies saved here and received ones. Rows waiting in the outbox repeat the same content.
const LISTED: &str =
    "conversation_id='' AND kind IN (0,1) AND direction IN (0,1) AND state NOT IN (1,3)";

impl PickKind {
    fn id(self) -> i64 {
        match self {
            Self::Emoji => 0,
            Self::Kaomoji => 1,
            Self::Symbol => 2,
            Self::Gif => 3,
        }
    }

    fn from_id(id: i64) -> Self {
        match id {
            0 => Self::Emoji,
            1 => Self::Kaomoji,
            2 => Self::Symbol,
            _ => Self::Gif,
        }
    }
}

impl Store {
    /// Pinned items first, then the newest. Repeated content appears once.
    pub fn panel_clips(&self, limit: usize) -> Result<Vec<PanelClip>> {
        let db = self.db()?;
        let mut query = db.prepare(&format!(
            "WITH ranked AS (
                SELECT row, kind, digest, direction, peer_name, at,
                    row_number() OVER (PARTITION BY kind, digest ORDER BY at DESC, row DESC) AS copy,
                    max(pinned) OVER (PARTITION BY kind, digest) AS held
                FROM activity WHERE {LISTED}
            )
            SELECT r.row, r.kind, CASE r.kind WHEN 0
                    THEN substr(CAST(p.payload AS TEXT), 1, {PREVIEW_CHARS}) ELSE p.preview END,
                r.direction, r.peer_name, r.at, r.held
            FROM ranked r JOIN activity_payloads p ON p.row=r.row
            WHERE r.copy=1 ORDER BY r.held DESC, r.at DESC, r.row DESC LIMIT ?1"
        ))?;
        Ok(query
            .query_map([limit as i64], |row| {
                Ok(PanelClip {
                    row: row.get(0)?,
                    kind: if row.get::<_, i64>(1)? == 0 {
                        Kind::Text
                    } else {
                        Kind::Image
                    },
                    text: row.get(2)?,
                    from: if row.get::<_, i64>(3)? == 1 {
                        Some(row.get(4)?)
                    } else {
                        None
                    },
                    at: row.get(5)?,
                    pinned: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn pin_clip(&self, row: i64, pinned: bool) -> Result<()> {
        let db = self.db()?;
        let count: i64 = db.query_row(
            "SELECT count(DISTINCT digest) FROM activity WHERE pinned=1",
            [],
            |row| row.get(0),
        )?;
        ensure!(
            !pinned || count < MAX_PINNED,
            "Unpin an item first. {MAX_PINNED} items can stay pinned."
        );
        db.execute(
            &format!(
                "UPDATE activity SET pinned=?2 WHERE {LISTED}
                 AND (kind, digest) IN (SELECT kind, digest FROM activity WHERE row=?1)"
            ),
            params![row, pinned],
        )?;
        Ok(())
    }

    pub fn remove_clip(&self, row: i64) -> Result<()> {
        self.db()?.execute(
            &format!(
                "DELETE FROM activity WHERE {LISTED}
                 AND (kind, digest) IN (SELECT kind, digest FROM activity WHERE row=?1)"
            ),
            [row],
        )?;
        Ok(())
    }

    /// Clears what the panel lists and keeps pinned items.
    pub fn clear_clips(&self) -> Result<()> {
        self.db()?.execute(
            &format!(
                "DELETE FROM activity WHERE {LISTED} AND (kind, digest) NOT IN
                 (SELECT kind, digest FROM activity WHERE pinned=1)"
            ),
            [],
        )?;
        Ok(())
    }

    /// Favorites first, then the most recent choices.
    pub fn panel_picks(&self) -> Result<Vec<Pick>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT kind, value, label, favorite FROM panel_picks ORDER BY favorite DESC, at DESC, rowid DESC",
        )?;
        Ok(query
            .query_map([], |row| {
                Ok(Pick {
                    kind: PickKind::from_id(row.get(0)?),
                    value: row.get(1)?,
                    label: row.get(2)?,
                    favorite: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn record_pick(&self, kind: PickKind, value: &str, label: &str) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        // A counter orders choices made within the same second.
        let at: i64 = tx.query_row(
            "SELECT coalesce(max(at), 0) + 1 FROM panel_picks",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO panel_picks (kind, value, label, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (kind, value) DO UPDATE SET at=excluded.at, label=excluded.label",
            params![kind.id(), value, label, at.max(now())],
        )?;
        tx.execute(
            "DELETE FROM panel_picks WHERE favorite=0 AND rowid NOT IN
             (SELECT rowid FROM panel_picks WHERE favorite=0 ORDER BY at DESC LIMIT ?1)",
            [RECENT_PICKS],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_favorite(
        &self,
        kind: PickKind,
        value: &str,
        label: &str,
        favorite: bool,
    ) -> Result<()> {
        self.db()?.execute(
            "INSERT INTO panel_picks (kind, value, label, at, favorite) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (kind, value) DO UPDATE SET favorite=excluded.favorite",
            params![kind.id(), value, label, now(), favorite],
        )?;
        Ok(())
    }

    pub fn clear_picks(&self) -> Result<()> {
        self.db()?
            .execute("DELETE FROM panel_picks WHERE favorite=0", [])?;
        Ok(())
    }

    /// Whether the desktop already agreed to the panel shortcut, so binding it asks nothing.
    pub fn shortcut_allowed(&self) -> Result<bool> {
        Ok(self
            .db()?
            .query_row("SELECT shortcut_allowed FROM settings", [], |row| {
                row.get(0)
            })?)
    }

    pub fn set_shortcut_allowed(&self, allowed: bool) -> Result<()> {
        self.db()?
            .execute("UPDATE settings SET shortcut_allowed=?1", [allowed])?;
        Ok(())
    }

    /// The desktop portal's token for pasting without asking again.
    pub fn paste_grant(&self) -> Result<Option<String>> {
        Ok(self
            .db()?
            .query_row("SELECT paste_grant FROM settings", [], |row| row.get(0))
            .optional()?
            .flatten())
    }

    pub fn save_paste_grant(&self, grant: Option<&str>) -> Result<()> {
        self.db()?
            .execute("UPDATE settings SET paste_grant=?1", [grant])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Item, Settings};

    fn store(directory: &std::path::Path) -> Result<Store> {
        Store::open(directory, "Test", &[7; 32])
    }

    fn copy(store: &Store, text: &str) -> Result<()> {
        store.capture(&Item::text(Kind::Text, text)?)?;
        Ok(())
    }

    #[test]
    fn keeps_local_copies_only_after_the_user_turns_history_on() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = store(profile.path())?;
        copy(&store, "before")?;
        assert!(store.panel_clips(50)?.is_empty());
        let settings = Settings {
            keep_history: true,
            ..store.settings()?
        };
        assert!(settings.quick_panel && !settings.sync && settings.auto_paste.is_none());
        store.set_settings(settings)?;
        assert_eq!(store.settings()?, settings);
        copy(&store, "first\nline")?;
        copy(&store, "second")?;
        copy(&store, "first\nline")?;
        let clips = store.panel_clips(50)?;
        assert_eq!(
            clips
                .iter()
                .map(|clip| clip.text.as_str())
                .collect::<Vec<_>>(),
            ["first\nline", "second"]
        );
        assert!(clips.iter().all(|clip| clip.from.is_none()));
        Ok(())
    }

    #[test]
    fn pinned_copies_stay_first_and_survive_clearing_and_trimming() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = store(profile.path())?;
        store.set_settings(Settings {
            keep_history: true,
            ..store.settings()?
        })?;
        copy(&store, "address")?;
        copy(&store, "address")?;
        let row = store.panel_clips(1)?[0].row;
        store.pin_clip(row, true)?;
        for number in 0..260 {
            copy(&store, &format!("copy {number}"))?;
        }
        let clips = store.panel_clips(400)?;
        assert!(clips[0].pinned && clips[0].text == "address");
        assert!(clips.len() <= 251);
        store.remove_clip(clips[1].row)?;
        assert_eq!(store.panel_clips(400)?.len(), clips.len() - 1);
        store.clear_clips()?;
        assert_eq!(store.panel_clips(400)?.len(), 1);
        store.pin_clip(store.panel_clips(1)?[0].row, false)?;
        store.clear_clips()?;
        assert!(store.panel_clips(400)?.is_empty());
        Ok(())
    }

    #[test]
    fn remembers_recent_choices_and_keeps_favorites() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let store = store(profile.path())?;
        store.set_favorite(PickKind::Kaomoji, "(^_^)", "Happy", true)?;
        for number in 0..70 {
            store.record_pick(PickKind::Symbol, &number.to_string(), "Number")?;
        }
        store.record_pick(PickKind::Symbol, "30", "Number")?;
        let picks = store.panel_picks()?;
        assert_eq!(picks.len(), 61);
        assert!(picks[0].favorite && picks[0].value == "(^_^)");
        assert_eq!(picks[1].value, "30");
        store.clear_picks()?;
        assert_eq!(store.panel_picks()?.len(), 1);
        store.save_paste_grant(Some("token"))?;
        assert_eq!(store.paste_grant()?.as_deref(), Some("token"));
        Ok(())
    }
}
