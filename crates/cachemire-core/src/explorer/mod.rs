//! The key tree's reads and writes, over a [`Session`](crate::session::Session) of the connection
//! named: [`browse`] lists the keyspace, [`search`] reads every value for the global search,
//! [`read`] reads one key and [`write`](mod@write) changes keys, fields and folders.

mod browse;
mod read;
mod search;
mod write;

pub use browse::*;
pub use read::*;
pub use search::*;
pub use write::*;

pub use crate::session::Checked;

#[cfg(test)]
mod tests;
