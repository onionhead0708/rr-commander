// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Progress of an operation from what the plugin reports: bytes, percent of
//! a file or percent of the whole, or nothing. It never goes back and never
//! passes the total.

use dc_core::{
    Control,
    operation::{OpContext, OpError, Progress},
};

use crate::{
    client::Caller,
    plugin::PluginError,
    prompts::{self, PluginPrompts},
    wire::{Answer, Ask, Step},
};

/// The counters, in "weight" ([`crate::contents::Slot::weight`]).
#[derive(Default)]
pub struct Meter {
    pub progress: Progress,
    /// The weight of the files that are done.
    finished: u64,
    /// One call works on several files.
    batch: Option<Batch>,
}

/// A call that works on several files, with nothing said about which one.
struct Batch {
    weight: u64,
    done: u64,
}

fn percent(total: u64, percent: u8) -> u64 {
    (u128::from(total) * u128::from(percent.min(100)) / 100) as u64
}

impl Meter {
    /// Counts a file in the totals.
    pub fn add(&mut self, weight: u64) {
        self.progress.total_files += 1;
        self.progress.total_bytes = self.progress.total_bytes.saturating_add(weight);
    }

    /// A file starts.
    pub fn begin(&mut self, weight: u64) {
        self.progress.current_total_bytes = weight;
        self.progress.current_done_bytes = 0;
    }

    /// The plugin did something.
    pub fn step(&mut self, step: Step) {
        let p = &mut self.progress;
        let weight = p.current_total_bytes;
        let mut current = p.current_done_bytes.saturating_add(step.bytes);
        if let Some(n) = step.file_percent {
            current = current.max(percent(weight, n));
        }
        if let Some(n) = step.total_percent {
            p.done_bytes = p.done_bytes.max(percent(p.total_bytes, n));
            if p.total_files == 1 {
                current = current.max(percent(weight, n));
            }
        }
        p.current_done_bytes = current.min(weight);
        p.done_bytes = p
            .done_bytes
            .max(self.finished.saturating_add(p.current_done_bytes))
            .min(p.total_bytes);
    }

    /// A call starts that packs or deletes files of `weight` together.
    pub fn begin_batch(&mut self, weight: u64) {
        self.batch = Some(Batch { weight, done: 0 });
    }

    /// The plugin did something in such a call (`ProcessDataProc` in
    /// `uwcxarchivecopyinoperation.pas`). The size of the current file is not
    /// known, so a percentage of it is shown as one of 100.
    fn batch_step(&mut self, step: Step) {
        let Some(batch) = &mut self.batch else { return };
        let p = &mut self.progress;
        let mut done = batch.done.saturating_add(step.bytes);
        if let Some(n) = step.total_percent {
            done = done.max(percent(batch.weight, n));
        }
        if let Some(n) = step.file_percent {
            if p.total_files == 1 {
                done = done.max(percent(batch.weight, n));
            } else {
                p.current_total_bytes = 100;
                p.current_done_bytes = n.min(100).into();
            }
        }
        batch.done = done.min(batch.weight);
        p.done_bytes = p
            .done_bytes
            .max(self.finished.saturating_add(batch.done))
            .min(p.total_bytes);
        if p.total_files == 1 {
            p.current_total_bytes = p.total_bytes;
            p.current_done_bytes = p.done_bytes;
        }
    }

    /// The call is done.
    pub fn end_batch(&mut self) {
        if let Some(batch) = self.batch.take() {
            self.finished = self.finished.saturating_add(batch.weight);
            let p = &mut self.progress;
            p.done_bytes = p.done_bytes.max(self.finished).min(p.total_bytes);
        }
    }

    /// Everything is done.
    pub fn finish(&mut self) {
        let p = &mut self.progress;
        p.done_files = p.total_files;
        p.done_bytes = p.total_bytes;
        p.current_done_bytes = p.current_total_bytes;
    }

    /// The file is done, skipped or failed.
    pub fn end(&mut self) {
        let p = &mut self.progress;
        self.finished = self.finished.saturating_add(p.current_total_bytes);
        p.done_files += 1;
        p.done_bytes = p.done_bytes.max(self.finished).min(p.total_bytes);
    }
}

/// What happens when a plugin asks for another volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volumes {
    /// The user is asked.
    Ask,
    /// It is told to abort: the archive is being changed, and only one file
    /// was copied.
    Refuse,
    /// The same, and it did ask.
    Refused,
}

/// An operation as the caller of a plugin.
pub struct OpCaller<'a> {
    pub ctx: &'a mut OpContext,
    pub prompts: &'a dyn PluginPrompts,
    pub plugin: String,
    pub meter: Meter,
    pub volumes: Volumes,
}

impl OpCaller<'_> {
    /// Shows the counters as they are.
    pub fn report(&mut self) {
        self.ctx.progress(&self.meter.progress);
    }
}

impl Caller for OpCaller<'_> {
    fn cancelled(&self) -> bool {
        self.ctx.control().is_cancelled()
    }

    fn progress(&mut self, step: Step) -> bool {
        match self.meter.batch {
            Some(_) => self.meter.batch_step(step),
            None => self.meter.step(step),
        }
        self.report();
        // While paused the plugin waits for this answer.
        self.ctx.check().is_ok()
    }

    fn ask(&mut self, ask: Ask) -> Answer {
        if self.volumes != Volumes::Ask && matches!(ask, Ask::Volume { .. }) {
            self.volumes = Volumes::Refused;
            return Answer::Volume(None);
        }
        prompts::answer(self.prompts, &self.plugin, ask, &self.control())
    }

    fn control(&self) -> Control {
        self.ctx.control().clone()
    }
}

/// The error an operation on `archive` ends with. A plugin that had to be
/// killed after a cancel is only logged: the user asked for it.
pub fn op_error(archive: &std::path::Path, err: PluginError) -> OpError {
    if err.is_cancelled() {
        return OpError::Aborted;
    }
    OpError::Io {
        path: archive.to_owned(),
        source: err.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(size: i32) -> Step {
        let mut step = Step::default();
        step.add(size);
        step
    }

    #[test]
    fn never_past_the_total() {
        let mut meter = Meter::default();
        meter.add(100);
        meter.add(0);
        meter.add(50);
        meter.begin(100);
        meter.step(step(80));
        meter.step(step(80));
        assert_eq!(meter.progress.current_done_bytes, 100);
        assert_eq!(meter.progress.done_bytes, 100);
        meter.end();
        meter.begin(0);
        meter.step(step(1000));
        assert_eq!(meter.progress.done_bytes, 100);
        meter.end();
        meter.begin(50);
        meter.step(step(-1050));
        assert_eq!(meter.progress.current_done_bytes, 25);
        assert_eq!(meter.progress.done_bytes, 125);
        meter.step(step(-10));
        assert_eq!(meter.progress.done_bytes, 125, "never back");
        meter.step(step(-100));
        meter.end();
        assert_eq!(meter.progress.done_bytes, 150);
        assert_eq!(meter.progress.done_files, 3);
    }

    #[test]
    fn calls_for_several_files() {
        let mut meter = Meter::default();
        for _ in 0..3 {
            meter.add(100);
        }
        meter.begin_batch(200);
        meter.batch_step(step(-1050));
        assert_eq!(meter.progress.current_done_bytes, 50);
        assert_eq!(meter.progress.done_bytes, 0, "of which file?");
        meter.batch_step(step(50));
        assert_eq!(meter.progress.done_bytes, 50);
        meter.batch_step(step(-50));
        assert_eq!(meter.progress.done_bytes, 100);
        meter.batch_step(step(1000));
        assert_eq!(meter.progress.done_bytes, 200);
        meter.end_batch();
        meter.begin_batch(100);
        meter.batch_step(step(-10));
        assert_eq!(meter.progress.done_bytes, 210);
        meter.end_batch();
        meter.finish();
        assert_eq!(meter.progress.done_bytes, 300);
        assert_eq!(meter.progress.done_files, 3);
    }

    #[test]
    fn percent_of_a_single_file() {
        let mut meter = Meter::default();
        meter.add(200);
        meter.begin(200);
        meter.step(step(-50));
        assert_eq!(meter.progress.current_done_bytes, 100);
        assert_eq!(meter.progress.done_bytes, 100);
    }

    #[test]
    fn huge_sizes() {
        let mut meter = Meter::default();
        meter.add(u64::MAX);
        meter.add(u64::MAX);
        meter.begin(u64::MAX);
        meter.step(step(-1100));
        meter.end();
        assert_eq!(meter.progress.done_bytes, u64::MAX);
    }
}
