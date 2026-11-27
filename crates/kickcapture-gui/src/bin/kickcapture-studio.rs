//! KickCapture Studio: review, title, render and publish the clips of a
//! recording. Installed with (and opened from) the KickCapture app.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![deny(unsafe_code)]

fn main() -> eframe::Result<()> {
    kickcapture_gui::run(kickcapture_gui::Mode::Studio)
}
