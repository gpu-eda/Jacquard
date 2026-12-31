//! Reports of the setup and hold violations in a run, for `sim` and `cosim`.

use crate::event_buffer::{report_violations, ReportingCtx, SimStats, TimingChecks};
use crate::flatten::FlattenedScriptV1;
use crate::path_timing::{PathTiming, States, ValueCheck};
use crate::timing_report::{
    ReportBuilder, ReportStats, RunMetadata, ViolationKind, ViolationRecord, DEFAULT_MAX_VIOLATIONS,
};
use std::path::PathBuf;

/// The bits of a state word that changed, given its old and new values and X bits. From
/// X to X isn't a change, whatever the values underneath. The kernels have the same rule.
pub fn changed_bits((old, old_x): (u32, u32), (new, new_x): (u32, u32)) -> u32 {
    (old ^ new) & !(old_x & new_x) | old_x ^ new_x
}

/// `--timing-report` / `--timing-summary` plumbing.
/// The report is built whenever either flag is requested; the
/// flags then choose whether to write JSON, print text, or both.
#[derive(Clone)]
pub struct TimingReportConfig {
    pub json_path: Option<PathBuf>,
    pub text_summary: bool,
    /// Per-cycle violations cap. `None` = unbounded, `Some(n)` = cap.
    pub max_violations: Option<usize>,
    pub metadata: RunMetadata,
}

impl TimingReportConfig {
    /// The cap for `--timing-report-max-violations`: the default if it isn't given, and
    /// none for 0.
    pub fn cap(max_violations: Option<usize>) -> Option<usize> {
        match max_violations {
            None => Some(DEFAULT_MAX_VIOLATIONS),
            Some(0) => None,
            Some(n) => Some(n),
        }
    }

    pub fn requested(&self) -> bool {
        self.json_path.is_some() || self.text_summary
    }

    /// Build a `ReportBuilder` when a report was requested (else `None`).
    /// Shared by every sim backend so the construction stays in one place.
    pub fn make_builder(&self) -> Option<ReportBuilder> {
        // Top-N for worst-slack ranking; small constant per ADR 0008 § 4.
        const WORST_SLACK_TOP_N: usize = 10;
        self.requested().then(|| {
            ReportBuilder::new(
                self.metadata.clone(),
                WORST_SLACK_TOP_N,
                self.max_violations,
            )
        })
    }

    /// Finalize `builder` against `stats` and emit JSON / text per the flags.
    /// `cycles_run` is the number of cycles whose violations were observed.
    pub fn emit_report(&self, builder: ReportBuilder, stats: &SimStats, cycles_run: u32) {
        let report_stats = ReportStats {
            setup_violations: stats.setup_violations,
            hold_violations: stats.hold_violations,
            setup_ruled_out: stats.setup_ruled_out,
            hold_ruled_out: stats.hold_ruled_out,
            events_dropped: stats.events_dropped,
            // violations_truncated + the TNS/THS totals are filled in by
            // builder.finalize(); default the rest so new report fields
            // don't have to be threaded through here.
            ..Default::default()
        };
        let report = builder.finalize(cycles_run, report_stats);
        if let Some(json_path) = &self.json_path {
            if let Err(e) = report.write_to_path(json_path) {
                clilog::error!(
                    "Failed to write timing report to {}: {}",
                    json_path.display(),
                    e
                );
            } else {
                clilog::info!(
                    "Timing report ({} violations) written to {}",
                    report.violations.len(),
                    json_path.display()
                );
            }
        }
        if self.text_summary {
            // stdout (not stderr/clilog) so the summary stays separable
            // from the violation/info noise that goes through clilog.
            print!("{}", report.format_summary());
        }
    }
}

/// Reports the timing violations of a backend that doesn't mix them with other events.
pub struct Violations<'a> {
    timing: &'a PathTiming,
    value_check: ValueCheck<'a>,
    /// For each state word, the flops that fail setup and those that fail hold.
    masks: Vec<u32>,
    stats: SimStats,
    report_cfg: &'a TimingReportConfig,
    builder: Option<ReportBuilder>,
}

impl<'a> Violations<'a> {
    /// `None` if the run has no timing.
    pub fn new(script: &'a FlattenedScriptV1, report_cfg: &'a TimingReportConfig) -> Option<Self> {
        let timing = script.path_timing.as_ref()?;
        Some(Self {
            timing,
            value_check: timing.value_check(),
            masks: timing.violation_masks(script.reg_io_state_size as usize),
            stats: Default::default(),
            report_cfg,
            builder: report_cfg.make_builder(),
        })
    }

    /// `states` ends with the state after `cycle_i`, and `changes` are the flops that
    /// took a new value in it, by state word.
    pub fn check(&mut self, states: States<'_>, cycle_i: usize, changes: &[(u32, u32)]) {
        let masks = std::mem::take(&mut self.masks);
        self.with_reporting(states, |stats, mut reporting| {
            for &(word, changed) in changes {
                let kinds = [ViolationKind::Setup, ViolationKind::Hold];
                for (kind, mask) in kinds.into_iter().zip(&masks[word as usize * 2..]) {
                    let bits = changed & mask;
                    if bits != 0 {
                        report_violations(&mut reporting, stats, kind, cycle_i as u32, word, bits);
                    }
                }
            }
        });
        self.masks = masks;
    }

    pub fn with_reporting(
        &mut self,
        states: States<'_>,
        report: impl FnOnce(&mut SimStats, ReportingCtx<'_, '_>),
    ) {
        let mut observer = (self.builder.as_mut()).map(|b| move |v: ViolationRecord| b.observe(v));
        let reporting = ReportingCtx {
            timing: Some(TimingChecks {
                timing: self.timing,
                value_check: &mut self.value_check,
                states,
            }),
            violation_observer: observer
                .as_mut()
                .map(|f| f as &mut dyn FnMut(ViolationRecord)),
        };
        report(&mut self.stats, reporting);
    }

    pub fn report(self, cycles: usize) {
        log_ruled_out(&self.stats);
        if let Some(builder) = self.builder {
            self.report_cfg
                .emit_report(builder, &self.stats, cycles as u32);
        }
    }
}

/// Say how many timing reports the values of their cycle ruled out.
pub fn log_ruled_out(stats: &SimStats) {
    if stats.setup_ruled_out + stats.hold_ruled_out > 0 {
        clilog::info!(
            "Timing reports ruled out by the values of their cycle: {} setup, {} hold",
            stats.setup_ruled_out,
            stats.hold_ruled_out
        );
    }
}
