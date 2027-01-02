//! Release discovery/transfer/validation/activation and image sync.

pub mod activation;
pub mod control;
mod controlled_transport;
pub mod database;
pub mod database_io;
pub mod database_manifest;
pub mod datasets;
pub mod discovery;
pub mod images_lock;
pub mod images_meta;
pub mod images_sync;
pub use crate::contracts::images_v2;
mod images_v2_io;
pub mod images_v2_sync;
pub mod once;
pub mod pair;
pub mod primitives;
pub mod release;
pub mod scheduler;
pub mod signature;
pub mod source_guard;
pub mod transport;
pub mod types;
pub mod validation;

pub mod jobs;
pub mod workers;
