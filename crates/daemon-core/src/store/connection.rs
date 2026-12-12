//! The Store has one SQLite connection and associated runtime state. A worker
//! owns both for the whole operation, including commit and snapshot publication.

use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, Mutex};

use anyhow::Result;

use super::Database;

pub(super) struct Slot {
    state: Mutex<State>,
    returned: Condvar,
}

enum State {
    Ready(Box<Database>),
    Busy,
    Poisoned,
}

impl Slot {
    pub(super) fn new(db: Database) -> Self {
        Self {
            state: Mutex::new(State::Ready(Box::new(db))),
            returned: Condvar::new(),
        }
    }

    pub(super) fn checkout(&self) -> Result<Lease<'_>> {
        let state = self.state.lock().expect("database handoff poisoned");
        let mut state = self
            .returned
            .wait_while(state, |s| matches!(s, State::Busy))
            .expect("database handoff poisoned");
        if matches!(*state, State::Poisoned) {
            anyhow::bail!("SQLite worker panicked, restart the daemon");
        }
        let State::Ready(db) = std::mem::replace(&mut *state, State::Busy) else {
            unreachable!("waited for an available database")
        };
        Ok(Lease {
            slot: self,
            db: Some(db),
        })
    }

    #[cfg(test)]
    pub(super) fn available(&self) -> bool {
        self.state
            .try_lock()
            .is_ok_and(|s| matches!(*s, State::Ready(_)))
    }
}

pub(super) struct Lease<'a> {
    slot: &'a Slot,
    db: Option<Box<Database>>,
}

impl Deref for Lease<'_> {
    type Target = Database;

    fn deref(&self) -> &Database {
        self.db.as_deref().expect("database held until lease drop")
    }
}

impl DerefMut for Lease<'_> {
    fn deref_mut(&mut self) -> &mut Database {
        self.db
            .as_deref_mut()
            .expect("database held until lease drop")
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let db = self.db.take().expect("return database once");
        // A panic can leave runtime state inconsistent with SQLite. Close the
        // connection outside the mutex and wake every waiter to fail closed.
        let poisoned = std::thread::panicking();
        let next = if poisoned {
            drop(db);
            State::Poisoned
        } else {
            State::Ready(db)
        };
        *self.slot.state.lock().expect("database handoff poisoned") = next;
        if poisoned {
            self.slot.returned.notify_all();
        } else {
            self.slot.returned.notify_one();
        }
    }
}
