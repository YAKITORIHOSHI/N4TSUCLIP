//! Reads the X11 clipboard and notices when another program takes it.
//!
//! Large pictures arrive in many small parts, and programs often encode them only when asked. A
//! read therefore waits for the next part instead of limiting the whole transfer.

use std::{
    cell::Cell,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};
use n4tsuclip_core::MAX_FILE_BYTES;
use x11rb::{
    COPY_DEPTH_FROM_PARENT, CURRENT_TIME,
    connection::Connection as _,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{
            Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, WindowClass,
        },
    },
    rust_connection::RustConnection,
};

const ANSWER_WAIT: Duration = Duration::from_secs(2);
const PICTURE_WAIT: Duration = Duration::from_secs(10);

pub struct X11Clipboard {
    conn: RustConnection,
    root: u32,
    clipboard: Atom,
    targets: Atom,
    incremental: Atom,
    property: Atom,
    changes: Cell<u64>,
}

/// Calls back for each new copy until the callback returns false or the display closes.
pub fn watch(changed: impl Fn() -> bool) {
    let watched = X11Clipboard::new();
    while let Ok(watcher) = &watched {
        match watcher.conn.wait_for_event() {
            Ok(Event::XfixesSelectionNotify(_)) if !changed() => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

impl X11Clipboard {
    pub fn new() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let atom = |name: &str| -> Result<Atom> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        let (clipboard, targets, incremental, property) = (
            atom("CLIPBOARD")?,
            atom("TARGETS")?,
            atom("INCR")?,
            atom("N4TSUCLIP_CLIPBOARD")?,
        );
        conn.xfixes_query_version(5, 0)?.reply()?;
        conn.xfixes_select_selection_input(
            root,
            clipboard,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?
        .check()?;
        Ok(Self {
            conn,
            root,
            clipboard,
            targets,
            incremental,
            property,
            changes: Cell::new(1),
        })
    }

    /// Goes up whenever the clipboard gets a new owner.
    pub fn sequence(&self) -> Result<u64> {
        // The server sends earlier events ahead of this reply.
        self.conn.get_input_focus()?.reply()?;
        while self.next_event()?.is_some() {}
        Ok(self.changes.get())
    }

    pub fn formats(&self) -> Result<Vec<String>> {
        let bytes = self.convert(self.targets, ANSWER_WAIT)?.unwrap_or_default();
        let names = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&atom| self.conn.get_atom_name(u32::from_ne_bytes(atom)))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(names
            .into_iter()
            .filter_map(|name| String::from_utf8(name.reply().ok()?.name).ok())
            .collect())
    }

    pub fn read(&self, format: &str) -> Result<Vec<u8>> {
        let target = self
            .conn
            .intern_atom(false, format.as_bytes())?
            .reply()?
            .atom;
        let wait = if format.starts_with("image/") {
            PICTURE_WAIT
        } else {
            ANSWER_WAIT
        };
        match self.convert(target, wait)? {
            Some(bytes) => Ok(bytes),
            None => bail!("The copied item is no longer available"),
        }
    }

    /// Returns nothing when no program offers this format.
    fn convert(&self, target: Atom, wait: Duration) -> Result<Option<Vec<u8>>> {
        // A window for each read keeps late parts of an abandoned one apart.
        let window = self.conn.generate_id()?;
        self.conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let result = self.transfer(window, target, wait);
        self.conn.destroy_window(window)?;
        self.conn.flush()?;
        result
    }

    fn transfer(&self, window: u32, target: Atom, wait: Duration) -> Result<Option<Vec<u8>>> {
        self.conn
            .convert_selection(window, self.clipboard, target, self.property, CURRENT_TIME)?;
        self.conn.flush()?;
        loop {
            match self.wait_event(wait)? {
                Event::SelectionNotify(event) if event.requestor == window => {
                    if event.property == x11rb::NONE {
                        return Ok(None);
                    }
                    break;
                }
                _ => {}
            }
        }
        // Deleting the property also asks an incremental owner for the first part.
        let first = self.take(window)?;
        if first.type_ != self.incremental {
            return Ok(Some(first.value));
        }
        let mut data = Vec::new();
        loop {
            match self.wait_event(wait)? {
                Event::PropertyNotify(event)
                    if event.window == window
                        && event.atom == self.property
                        && event.state == Property::NEW_VALUE =>
                {
                    let part = self.take(window)?;
                    if part.value.is_empty() {
                        return Ok(Some(data));
                    }
                    ensure!(
                        data.len() + part.value.len() <= MAX_FILE_BYTES,
                        "The copied item exceeds 64 MiB"
                    );
                    data.extend_from_slice(&part.value);
                }
                _ => {}
            }
        }
    }

    fn take(&self, window: u32) -> Result<x11rb::protocol::xproto::GetPropertyReply> {
        Ok(self
            .conn
            .get_property(true, window, self.property, AtomEnum::ANY, 0, u32::MAX / 4)?
            .reply()?)
    }

    fn next_event(&self) -> Result<Option<Event>> {
        let event = self.conn.poll_for_event()?;
        if matches!(event, Some(Event::XfixesSelectionNotify(_))) {
            self.changes.set(self.changes.get() + 1);
        }
        Ok(event)
    }

    fn wait_event(&self, wait: Duration) -> Result<Event> {
        let until = Instant::now() + wait;
        loop {
            if let Some(event) = self.next_event()? {
                return Ok(event);
            }
            ensure!(
                Instant::now() < until,
                "The program with the copied item did not answer"
            );
            thread::sleep(Duration::from_millis(4));
        }
    }
}
