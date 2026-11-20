//! Persistent storage: layout, append-only journal and manifest.
//!
//! The journal (`journal.ndjson`) is the source of truth: one JSON object per
//! line, appended (and fsynced) after each segment is durably renamed into
//! place. It is O(1) per segment regardless of recording length, and a crash
//! can at worst truncate the final line, which replay tolerates. The
//! manifest is a periodically refreshed, atomically replaced snapshot of the
//! replayed journal, for humans and other tools.

mod journal;
mod layout;
mod manifest;

pub use journal::{Journal, JournalEntry};
pub use layout::{JOURNAL_FILE, MANIFEST_FILE, METADATA_FILE, RecordingLayout, SEGMENTS_DIR};
pub use manifest::{
    InitRecord, LiveOutputState, Manifest, MissingRecord, OutputRecord, RecordingMetadata, SegmentRecord, SessionInfo,
    SourceInfo,
};
