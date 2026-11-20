//! Stream metadata and quality selection (provider independent).

mod quality;

pub use quality::{QualityInfo, StreamQuality, qualities_from_master, select_quality};
