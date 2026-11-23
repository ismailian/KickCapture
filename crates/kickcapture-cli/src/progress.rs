//! The terminal's [`Reporter`]: lines above, one progress bar per step.

use std::{sync::Mutex, time::Duration};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_pipeline::Reporter;

use crate::logging;

#[derive(Debug, Default)]
pub struct CliReporter {
    bar: Mutex<Option<(String, ProgressBar)>>,
}

impl CliReporter {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Reporter for CliReporter {
    fn info(&self, msg: &str) {
        logging::print_line(&format!(" {msg}"));
    }

    fn warn(&self, msg: &str) {
        logging::print_line(&format!(" {msg}"));
    }

    fn progress(&self, stage: &str, done: u64, total: u64, unit: &str) {
        let mut slot = self.bar.lock().unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().is_none_or(|(s, _)| s != stage) {
            if let Some((_, old)) = slot.take() {
                old.finish_and_clear();
            }
            let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(4));
            let bar = multi.add(ProgressBar::new(total));
            let template = if unit == "‰" {
                " {prefix} [{bar:30}] {percent}% ETA {eta}".to_owned()
            } else {
                format!(" {{prefix}} [{{bar:30}}] {{pos}}/{{len}} {unit}, ETA {{eta}}")
            };
            bar.set_style(ProgressStyle::with_template(&template).unwrap_or_else(|_| ProgressStyle::default_bar()).progress_chars("=> "));
            bar.set_prefix(stage.to_owned());
            bar.enable_steady_tick(Duration::from_millis(250));
            logging::set_active(Some(multi));
            *slot = Some((stage.to_owned(), bar));
        }
        if let Some((_, bar)) = slot.as_ref() {
            bar.set_length(total.max(1));
            bar.set_position(done);
        }
    }

    fn step_done(&self) {
        if let Some((_, bar)) = self.bar.lock().unwrap_or_else(|p| p.into_inner()).take() {
            bar.finish_and_clear();
            logging::set_active(None);
        }
    }
}
