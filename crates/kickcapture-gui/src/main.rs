//! KickCapture desktop app: record, watch and clip Kick livestreams. The
//! clip studio is its own app (`kickcapture-studio`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![deny(unsafe_code)]

fn main() -> eframe::Result<()> {
    kickcapture_gui::run(kickcapture_gui::Mode::Capture)
}
