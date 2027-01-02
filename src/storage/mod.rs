//! Directory/ZIP stores, generation pointers, snapshots.

pub(crate) mod block_filters;
pub mod database;
pub(crate) mod frozen;
pub mod generation;
pub(crate) mod identity;
pub(crate) mod images;
pub(crate) mod inspection;
pub(crate) mod json_view;
mod objects;
pub(crate) mod projection;
pub(crate) mod source_guard;
pub mod sqlite;
mod store;
pub(crate) mod validation;
pub(crate) mod zip_validation;

pub use generation::{activated_pair, activated_root, excel_path_of, gamedata_pair_path_for_read};
pub(crate) use store::normalize_zip_member_name;
pub use store::{
    write_zip_entries, DirectoryStore, JsonStore, StoreError, ZipDirectoryBackend, ZipStore,
};

pub(crate) mod digest;

pub(crate) mod admission;
