//! Assertions, `$stop`, `$finish` and `$display`, read from the state after each edge.

/// Raise an event for each assertion, `$stop`, `$finish` and `$display` whose
/// condition is high in `snapshot`, the state after `cycle_i`. Prints the displays, with
/// `time` as `$time`.
pub fn raise_state_events(
    script: &crate::flatten::FlattenedScriptV1,
    snapshot: &[u32],
    cycle_i: usize,
    time: u64,
    events: &mut crate::event_buffer::EventBuffer,
) {
    use crate::aig::SimControlType;
    use crate::display::Bit;
    use crate::event_buffer::{Event, EventBuffer, EventType};
    use crate::flatten::DisplayArgBit;
    use crate::path_timing::States;
    use std::io::Write;

    let state = States::new(script, snapshot);
    let raise = |events: &mut EventBuffer, event_type: EventType, message_id: u32| {
        events.push(Event {
            event_type: event_type as u32,
            message_id,
            cycle: cycle_i as u32,
            ..Default::default()
        });
    };

    // As in Verilog, an unknown condition to check or print is false, but an assertion of
    // an unknown value fails.
    let is_one = |pos: u32| state.bit(0, pos) && !state.is_x(0, pos);
    for assertion in &script.assertion_positions {
        let pos = assertion.condition_pos;
        let fails_if_unknown = assertion.control_type.is_none();
        let fires = assertion.enable_pos.is_none_or(is_one)
            && (is_one(pos) || fails_if_unknown && state.is_x(0, pos));
        if fires {
            let event_type = match assertion.control_type {
                None => EventType::AssertFail,
                Some(SimControlType::Stop) => EventType::Stop,
                Some(SimControlType::Finish) => EventType::Finish,
            };
            raise(events, event_type, assertion.message_id);
            clilog::debug!("[cycle {}] Fired: {:?}", cycle_i, assertion);
        }
    }
    let mut text = Vec::new();
    for display in &script.display_positions {
        if !is_one(display.enable_pos) {
            continue;
        }
        let arg = |&arg: &DisplayArgBit| match arg {
            DisplayArgBit::Constant(bit) => bit,
            DisplayArgBit::Signal(pos) if state.is_x(0, pos) => Bit::X,
            DisplayArgBit::Signal(pos) if state.bit(0, pos) => Bit::One,
            DisplayArgBit::Signal(_) => Bit::Zero,
        };
        let args: Vec<_> = display.args.iter().map(arg).collect();
        display.message.render(&args, time, &mut text);
        raise(events, EventType::Display, display.cell_id as u32);
    }
    if !text.is_empty() {
        std::io::stdout()
            .write_all(&text)
            .expect("can't write to stdout");
    }
}

/// Log how the simulation ended.
pub fn report_end(
    control: &crate::event_buffer::SimControl,
    cycles: usize,
    stats: &crate::event_buffer::SimStats,
) {
    use crate::event_buffer::SimControl;
    match control {
        SimControl::Continue => clilog::info!("Simulation completed {} cycles", cycles),
        SimControl::Pause => {
            clilog::info!("Simulation paused at cycle {} ($stop encountered)", cycles)
        }
        SimControl::Terminate => clilog::info!(
            "Simulation terminated at cycle {} ($finish encountered)",
            cycles
        ),
    }
    if stats.assertion_failures > 0 {
        clilog::warn!("Total assertion failures: {}", stats.assertion_failures);
    }
}

/// Checks each cycle's assertions, `$stop`, `$finish` and `$display`, for backends
/// whose kernels don't raise events of their own in the same buffer.
pub struct StateEvents<'a> {
    script: &'a crate::flatten::FlattenedScriptV1,
    buffer: Box<crate::event_buffer::EventBuffer>,
    stats: crate::event_buffer::SimStats,
    control: crate::event_buffer::SimControl,
    ended_at: Option<usize>,
}

impl<'a> StateEvents<'a> {
    pub fn new(script: &'a crate::flatten::FlattenedScriptV1) -> Self {
        Self {
            script,
            buffer: Box::new(crate::event_buffer::EventBuffer::new()),
            stats: Default::default(),
            control: crate::event_buffer::SimControl::Continue,
            ended_at: None,
        }
    }

    /// Whether the design has anything to check.
    pub fn is_needed(script: &crate::flatten::FlattenedScriptV1) -> bool {
        !script.assertion_positions.is_empty() || !script.display_positions.is_empty()
    }

    /// Handle the events in `snapshot`, the state after `cycle_i`, whose edge was at
    /// `time`. Returns false if they end the simulation.
    pub fn check(&mut self, snapshot: &[u32], cycle_i: usize, time: u64) -> bool {
        use crate::event_buffer::{process_events, AssertConfig, ReportingCtx, SimControl};
        if !Self::is_needed(self.script) {
            return true;
        }
        self.buffer.reset();
        raise_state_events(self.script, snapshot, cycle_i, time, &mut self.buffer);
        match process_events(
            &self.buffer,
            &AssertConfig::default(),
            &mut self.stats,
            ReportingCtx::default(),
            |_, _, _| {},
        ) {
            SimControl::Continue => true,
            SimControl::Pause => {
                self.control = SimControl::Pause;
                true
            }
            SimControl::Terminate => {
                self.control = SimControl::Terminate;
                self.ended_at = Some(cycle_i + 1);
                false
            }
        }
    }

    pub fn assertion_failures(&self) -> usize {
        // Only assertions use the buffer, as nothing makes a `$stop` or `$finish` yet.
        (self.stats.assertion_failures + self.stats.events_dropped) as usize
    }

    pub fn report(&self, cycles: usize) {
        report_end(&self.control, self.ended_at.unwrap_or(cycles), &self.stats);
    }
}
