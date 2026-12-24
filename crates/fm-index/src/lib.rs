//! Instant filename search index (see `docs/ARCHITECTURE.md`, M3/M4).

#![warn(missing_docs)]

pub mod arena;
pub mod filter;
pub mod r#gen;
pub mod query;
pub mod rank;
pub mod snapshot;
#[cfg(windows)]
pub mod usage;
#[cfg(windows)]
pub mod win;

pub use arena::{EntryId, Index, Meta};
pub use filter::Calendar;
pub use query::{CancelToken, EntryKind, KindKey, Order, Query, Results, SearchOptions, SortEntry, parse_query, parse_query_at};
pub use snapshot::SnapshotError;
