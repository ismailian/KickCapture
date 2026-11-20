//! Generic HLS support: playlist model and parser. Nothing in here knows
//! about Kick except that the parser understands the `#EXT-X-PREFETCH`
//! extension (as a *hint*, never as a completed segment).

pub mod parser;
pub mod playlist;

pub use parser::{parse, parse_media_playlist};
pub use playlist::{
    ByteRange, InitSection, KeyInfo, MasterPlaylist, MediaPlaylist, MediaSegment, MediaType, Playlist,
    PrefetchHint, Rendition, Variant,
};
