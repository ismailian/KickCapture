//! Crash / interruption recovery.
//!
//! Rebuilds the recording state from the journal, then reconciles it with
//! what is actually on disk:
//!
//! 1. `.part` / temp / unconfirmed prefetch files are removed (never
//!    mistaken for completed segments);
//! 2. every journaled segment is checked for presence, size and (optionally)
//!    BLAKE3 checksum; failures become recorded gaps;
//! 3. complete segment files that were renamed into place but not yet
//!    journaled when the process died are adopted (the rename only happens
//!    after a full, validated, fsynced write).

use std::{collections::HashSet, path::Path};

use chrono::Utc;

use crate::{
    Error, Result,
    downloader::hash_file,
    storage::{InitRecord, Journal, JournalEntry, Manifest, MissingRecord, RecordingLayout, SegmentRecord},
};

#[derive(Debug, Default, Clone)]
pub struct RecoveryReport {
    pub segments_valid: u64,
    pub segments_invalid: Vec<(u32, u64, String)>,
    pub segments_adopted: u64,
    pub temp_files_removed: u64,
    pub journal_lines_skipped: usize,
}

#[derive(Debug, Clone)]
pub struct RecoveredSession {
    pub layout: RecordingLayout,
    pub manifest: Manifest,
    pub report: RecoveryReport,
}

/// Reads the recording state without modifying anything (used by
/// `inspect`).
pub fn read_manifest(layout: &RecordingLayout) -> Result<(Manifest, usize)> {
    let journal = layout.journal_path();
    if journal.is_file() {
        let (entries, skipped) = Journal::read_all(&journal)?;
        Ok((Manifest::from_entries(entries), skipped))
    } else {
        Ok((Manifest::load(&layout.manifest_path())?, 0))
    }
}

/// Loads and repairs an interrupted recording. Blocking (disk scan and
/// hashing); call through `spawn_blocking` from async code.
pub fn load_session(dir: &Path, verify_checksums: bool) -> Result<RecoveredSession> {
    let layout = RecordingLayout::open(dir)?;
    let (mut manifest, skipped) = read_manifest(&layout)?;
    let mut report = RecoveryReport { journal_lines_skipped: skipped, ..Default::default() };

    if !layout.journal_path().is_file() {
        // Manifest-only recording: seed a journal so recovery can continue.
        let j = Journal::open(&layout.journal_path())?;
        for s in &manifest.segments {
            j.append_blocking(&JournalEntry::Segment(s.clone()), false)?;
        }
    }
    let journal = Journal::open(&layout.journal_path())?;

    // 1. temp files
    for dir in [layout.root().to_path_buf(), layout.segments_dir()] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if (name.ends_with(".part") || name.ends_with(".tmp") || name.starts_with("prefetch-"))
                && std::fs::remove_file(entry.path()).is_ok() {
                    report.temp_files_removed += 1;
                }
        }
    }

    // 2. verify journaled segments
    let invalid = check_segments(&layout, &manifest, verify_checksums);
    report.segments_valid = manifest.segments.len() as u64 - invalid.len() as u64;
    for (epoch, sequence, reason) in &invalid {
        let e = JournalEntry::Discard(MissingRecord {
            epoch: *epoch,
            sequence: *sequence,
            reason: format!("recovery: {reason}"),
            detected_at: Utc::now(),
        });
        journal.append_blocking(&e, false)?;
        manifest.apply(e);
    }
    report.segments_invalid = invalid;

    // 3. adopt orphans
    let known: HashSet<String> = manifest.segments.iter().map(|s| s.filename.clone()).collect();
    let known_inits: HashSet<String> = manifest.inits.iter().map(|i| i.filename.clone()).collect();
    let avg_duration = if manifest.segments.is_empty() {
        0.0
    } else {
        manifest.total_duration_seconds / manifest.segments.len() as f64
    };
    let default_init = manifest.inits.last().map(|i| i.id.clone());
    let mut adopted = Vec::new();
    if let Ok(rd) = std::fs::read_dir(layout.segments_dir()) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_prefix("init-").and_then(|n| n.strip_suffix(".mp4")) {
                if !known_inits.contains(&name)
                    && let Ok((size, checksum)) = hash_file(&entry.path())
                {
                    adopted.push(JournalEntry::Init(InitRecord { id: id.to_owned(), filename: name, size, checksum }));
                }
                continue;
            }
            let Some((epoch, sequence)) = RecordingLayout::parse_segment_name(&name) else { continue };
            if known.contains(&name) {
                continue;
            }
            let Ok((size, checksum)) = hash_file(&entry.path()) else { continue };
            if size == 0 {
                continue;
            }
            adopted.push(JournalEntry::Segment(SegmentRecord {
                epoch,
                sequence,
                filename: name,
                // Exact duration is only known from the playlist; use the
                // recording's average for metadata purposes.
                duration: avg_duration,
                size,
                checksum,
                status: "recovered".into(),
                discontinuity: false,
                init: if name_is_fragment(&entry.path()) { default_init.clone() } else { None },
                program_date_time: None,
            }));
        }
    }
    for e in adopted {
        if matches!(e, JournalEntry::Segment(_)) {
            report.segments_adopted += 1;
        }
        journal.append_blocking(&e, false)?;
        manifest.apply(e);
    }
    journal.append_blocking(
        &JournalEntry::Status {
            status: crate::recorder::RecordingStatus::Recovering,
            at: Utc::now(),
            reason: Some("recovery".into()),
        },
        true,
    )?;
    manifest.sort();
    manifest
        .save(&layout.manifest_path())
        .map_err(|e| Error::Recovery(format!("writing manifest: {e}")))?;
    Ok(RecoveredSession { layout, manifest, report })
}

fn check_file(path: &Path, size: u64, checksum: &str, hash: bool) -> Option<String> {
    match std::fs::metadata(path) {
        Err(_) => Some("file is missing".to_owned()),
        Ok(m) if m.len() != size => Some(format!("size {} != journaled {size}", m.len())),
        Ok(_) if hash => match hash_file(path) {
            Ok((_, h)) if h == checksum => None,
            Ok(_) => Some("checksum mismatch".to_owned()),
            Err(e) => Some(format!("unreadable: {e}")),
        },
        Ok(_) => None,
    }
}

/// Checks every journaled segment (presence, size, optionally BLAKE3).
/// Read-only. Returns `(epoch, sequence, problem)` for each bad segment.
pub fn check_segments(layout: &RecordingLayout, manifest: &Manifest, hash: bool) -> Vec<(u32, u64, String)> {
    manifest
        .segments
        .iter()
        .filter_map(|s| {
            let path = layout.segment_path(&s.filename);
            // Segments already in the live output may be deleted by design.
            if manifest.is_appended(s.epoch, s.sequence) && !path.exists() {
                return None;
            }
            check_file(&path, s.size, &s.checksum, hash).map(|p| (s.epoch, s.sequence, p))
        })
        .collect()
}

/// Read-only integrity check of a recording directory: segments and
/// initialization sections against their journaled size and checksum.
#[derive(Debug, Default)]
pub struct VerifyReport {
    pub segments_checked: u64,
    pub bad_segments: Vec<(u32, u64, String)>,
    pub bad_inits: Vec<(String, String)>,
}

pub fn verify(dir: &Path) -> Result<VerifyReport> {
    let layout = RecordingLayout::open(dir)?;
    let (manifest, _) = read_manifest(&layout)?;
    let bad_inits = manifest
        .inits
        .iter()
        .filter_map(|i| {
            check_file(&layout.segment_path(&i.filename), i.size, &i.checksum, true).map(|p| (i.id.clone(), p))
        })
        .collect();
    Ok(VerifyReport {
        segments_checked: manifest.segments.len() as u64,
        bad_segments: check_segments(&layout, &manifest, true),
        bad_inits,
    })
}

fn name_is_fragment(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "m4s")
}
