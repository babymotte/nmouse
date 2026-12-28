//! Control of senders and receivers by means of IS-05 and of channel mappings by means of IS-08, and
//! monitoring by means of IS-12.

pub mod client;
pub mod compat;
pub mod endpoint;
pub mod mapping;
pub mod monitor;
pub mod reader;
pub mod restore;
pub mod route;
pub mod switch;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

/// Changes of the same resource are made one after the other.
#[derive(Clone, Default)]
struct Locks(Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>);

impl Locks {
    fn get(&self, id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
        self.0
            .lock()
            .expect("lock is never poisoned")
            .entry(id)
            .or_default()
            .clone()
    }
}
