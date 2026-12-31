//! How the clock edges of a design relate, for the slack of paths between them
//! (Decision 0036).

use crate::aig::ClockEdge;
use std::collections::BTreeMap;

/// The clocks that paths are timed against.
#[derive(Debug, Clone)]
pub enum Clocking {
    /// Every path has this period, in ps. It's for designs that use one clock edge, and for
    /// `sim`, because a VCD doesn't say which clocks it has.
    One(u64),
    Several(ClockTree),
}

impl Clocking {
    pub fn main_period_ps(&self) -> u64 {
        match self {
            Self::One(period_ps) => *period_ps,
            Self::Several(tree) => tree.main_period_ps,
        }
    }

    /// How a clock pin's edge counts. `edge` is what `AIG::clock_edges` has for it.
    pub fn timed_edge(&self, edge: Option<ClockEdge>) -> TimedEdge {
        match (self, edge) {
            (Self::One(_), _) | (_, None) => TimedEdge::Unknown,
            (Self::Several(tree), Some(edge)) if tree.clocks.contains_key(&edge.source) => {
                TimedEdge::Of(edge)
            }
            _ => TimedEdge::Undeclared,
        }
    }

    /// What a path has to meet, or `None` if its clocks aren't related.
    pub fn relation(&self, launch: TimedEdge, capture: TimedEdge) -> Option<Relation> {
        match (self, launch, capture) {
            (Self::One(period_ps), ..) => Some(Relation {
                setup_ps: *period_ps,
                hold: true,
            }),
            (Self::Several(tree), TimedEdge::Of(launch), TimedEdge::Of(capture)) => {
                tree.relation(launch, capture)
            }
            // Most likely it's on the same clock. Better a false report than a missing one.
            (Self::Several(tree), TimedEdge::Unknown, TimedEdge::Of(capture)) => {
                tree.relation(capture, capture)
            }
            _ => None,
        }
    }
}

/// The clock edge at one end of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimedEdge {
    /// Nothing says which it is, as for a RAM that the AIG doesn't model.
    Unknown,
    /// Its clock isn't one of the declared ones. They all count as one, because a net without
    /// a driver gives every flop on it a clock of its own.
    Undeclared,
    Of(ClockEdge),
}

impl From<u64> for Clocking {
    fn from(period_ps: u64) -> Self {
        Self::One(period_ps)
    }
}

/// What a path between two clock edges has to meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relation {
    /// The shortest time from an edge of the launching clock to the next of the capturing one.
    pub setup_ps: u64,
    /// Whether both can come at the same time, so that new data can race the old.
    pub hold: bool,
}

/// Clocks by the pin that drives them, as in [`ClockEdge::source`].
#[derive(Debug, Clone)]
pub struct ClockTree {
    main_period_ps: u64,
    clocks: BTreeMap<usize, Clock>,
}

#[derive(Debug, Clone)]
struct Clock {
    period_ps: u64,
    /// For a divided clock, the edge of its parent on which it rises, and on which it falls.
    moves_on: Option<[ClockEdge; 2]>,
    /// Whether the delays of its tree are known, which hold checks need.
    hold: bool,
}

impl ClockTree {
    /// `main_period_ps` is only for reports and the log.
    pub fn new(main_period_ps: u64) -> Self {
        let clocks = BTreeMap::new();
        Self {
            main_period_ps,
            clocks,
        }
    }

    /// Add a clock that comes from outside, and is high for half its period.
    pub fn add_input(&mut self, source: usize, period_ps: u64) {
        self.add(source, period_ps, None);
    }

    /// Add a divided clock. `moves_on` are the edges of its parent on which it rises and falls.
    pub fn add_divided(&mut self, source: usize, period_ps: u64, moves_on: [ClockEdge; 2]) {
        self.add(source, period_ps, Some(moves_on));
    }

    fn add(&mut self, source: usize, period_ps: u64, moves_on: Option<[ClockEdge; 2]>) {
        let clock = Clock {
            period_ps,
            moves_on,
            hold: true,
        };
        self.clocks.insert(source, clock);
    }

    /// Don't check hold on paths from or to a clock.
    pub fn leave_out_hold(&mut self, source: usize) {
        if let Some(clock) = self.clocks.get_mut(&source) {
            clock.hold = false;
        }
    }

    /// The period of the clock that a pin drives, if it has been added.
    pub fn period_ps(&self, source: usize) -> Option<u64> {
        self.clocks.get(&source).map(|clock| clock.period_ps)
    }

    #[cfg(test)]
    pub fn periods(&self) -> Vec<u64> {
        self.clocks.values().map(|clock| clock.period_ps).collect()
    }

    /// The relation of each clock's rising edge to itself.
    #[cfg(test)]
    pub fn own_relations(&self) -> Vec<Relation> {
        let falling = false;
        let edges = self
            .clocks
            .keys()
            .map(|&source| ClockEdge { source, falling });
        edges.filter_map(|edge| self.relation(edge, edge)).collect()
    }

    /// An edge, the edge of the parent clock that causes it, and so on up to the root.
    fn causes(&self, edge: ClockEdge) -> Vec<ClockEdge> {
        let mut chain = vec![edge];
        while let Some(clock) = self.clocks.get(&chain[chain.len() - 1].source) {
            let Some(moves_on) = clock.moves_on else {
                break;
            };
            let cause = moves_on[usize::from(chain[chain.len() - 1].falling)];
            assert!(!chain.contains(&cause), "a clock is divided from itself");
            chain.push(cause);
        }
        chain
    }

    /// The pin and period of the clock that an edge's clock comes from.
    pub fn root(&self, edge: ClockEdge) -> Option<(usize, u64)> {
        let source = self.causes(edge).last()?.source;
        Some((source, self.clocks.get(&source)?.period_ps))
    }

    /// `None` if the clocks have no known relation, or if either isn't declared.
    pub fn relation(&self, launch: ClockEdge, capture: ClockEdge) -> Option<Relation> {
        let period = |edge: ClockEdge| self.period_ps(edge.source);
        period(launch).and(period(capture))?;
        let hold = self.clocks[&launch.source].hold && self.clocks[&capture.source].hold;
        let (from, to) = (self.causes(launch), self.causes(capture));
        // Both only come on the nearest edge that causes both. A divider's state
        // decides on which of them, so they can be one apart.
        for (i, &edge) in from.iter().enumerate() {
            let Some(j) = to.iter().position(|&e| e == edge) else {
                continue;
            };
            // The rise and fall of one clock never come together.
            let opposite = i > 0 && j > 0 && from[i - 1].source == to[j - 1].source;
            return Some(Relation {
                setup_ps: period(edge)?,
                hold: hold && !opposite,
            });
        }
        let (from, to) = (from[from.len() - 1], to[to.len() - 1]);
        (from.source == to.source).then_some(Relation {
            setup_ps: period(from)? / 2,
            hold: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLK: usize = 1;
    const DIV: usize = 2;
    const DIV_N: usize = 3;
    const DIV4: usize = 4;
    const TCK: usize = 5;

    fn rise(source: usize) -> ClockEdge {
        let falling = false;
        ClockEdge { source, falling }
    }

    fn fall(source: usize) -> ClockEdge {
        let falling = true;
        ClockEdge { source, falling }
    }

    /// The clocks of `tests/derived_clock_crossing`, and a separate one.
    fn tree() -> ClockTree {
        let mut tree = ClockTree::new(100);
        tree.add_input(CLK, 100);
        tree.add_divided(DIV, 200, [rise(CLK); 2]);
        tree.add_divided(DIV_N, 200, [fall(CLK); 2]);
        tree.add_divided(DIV4, 400, [rise(DIV); 2]);
        tree.add_input(TCK, 700);
        tree
    }

    #[test]
    fn each_pair_of_edges_has_its_distance() {
        let tree = tree();
        let relation = |a, b| tree.relation(a, b).map(|r| (r.setup_ps, r.hold));
        for (launch, capture, expected) in [
            // One clock: its period, and half of it between opposite edges.
            (rise(CLK), rise(CLK), (100, true)),
            (rise(CLK), fall(CLK), (50, false)),
            (rise(DIV), rise(DIV), (200, true)),
            (rise(DIV), fall(DIV), (100, false)),
            (rise(DIV4), rise(DIV4), (400, true)),
            (rise(DIV4), fall(DIV4), (200, false)),
            // A clock and one divided from it.
            (rise(CLK), rise(DIV), (100, true)),
            (rise(DIV), rise(DIV4), (200, true)),
            (rise(CLK), rise(DIV4), (100, true)),
            // `DIV4` moves when `DIV` rises, so never when it falls.
            (fall(DIV), rise(DIV4), (100, false)),
            // `DIV_N` moves when `CLK` falls.
            (rise(DIV), rise(DIV_N), (50, false)),
            (fall(CLK), rise(DIV_N), (100, true)),
        ] {
            assert_eq!(
                relation(launch, capture),
                Some(expected),
                "{launch:?} {capture:?}"
            );
            assert_eq!(
                relation(capture, launch),
                Some(expected),
                "{capture:?} {launch:?}"
            );
        }
        assert_eq!(relation(rise(CLK), rise(TCK)), None);
        assert_eq!(relation(rise(CLK), rise(99)), None);
        assert_eq!(relation(rise(99), rise(99)), None);
    }

    /// Count edges of the same clocks over every way that the dividers can start.
    #[test]
    fn no_pair_comes_closer_than_its_distance() {
        let tree = tree();
        let mut closest: BTreeMap<(ClockEdge, ClockEdge), u64> = BTreeMap::new();
        for start in 0..8u32 {
            let bit = |i: u32| start >> i & 1 != 0;
            let (mut div, mut div_n, mut div4) = (bit(0), bit(1), bit(2));
            let mut events: Vec<(u64, ClockEdge)> = Vec::new();
            let edge = |source, high: bool| if high { rise(source) } else { fall(source) };
            for t in (0..1600).step_by(50) {
                let clk = t % 100 == 0;
                events.push((t, edge(CLK, clk)));
                if clk {
                    div = !div;
                    events.push((t, edge(DIV, div)));
                    if div {
                        div4 = !div4;
                        events.push((t, edge(DIV4, div4)));
                    }
                } else {
                    div_n = !div_n;
                    events.push((t, edge(DIV_N, div_n)));
                }
            }
            for &(from, launch) in &events {
                for &(to, capture) in events.iter().filter(|e| e.0 >= from) {
                    let relation = tree.relation(launch, capture).unwrap();
                    if to == from {
                        assert!(relation.hold, "{launch:?} and {capture:?} come together");
                    } else {
                        let gap = closest.entry((launch, capture)).or_insert(u64::MAX);
                        *gap = (*gap).min(to - from);
                    }
                }
            }
        }
        for ((launch, capture), gap) in closest {
            let setup_ps = tree.relation(launch, capture).unwrap().setup_ps;
            assert_eq!(setup_ps, gap, "{launch:?} to {capture:?}");
        }
    }

    #[test]
    fn unknown_and_undeclared_clocks() {
        let clocking = Clocking::Several(tree());
        let known = |source| clocking.timed_edge(Some(rise(source)));
        let unknown = clocking.timed_edge(None);
        // Flops on nets without a driver don't each get arrivals of their own.
        assert_eq!(known(98), known(99));
        assert_eq!(clocking.relation(known(98), known(DIV)), None);
        // A path from an unknown clock is checked as if it was the flop's own.
        let own = clocking.relation(known(DIV), known(DIV));
        assert!(own.is_some());
        assert_eq!(clocking.relation(unknown, known(DIV)), own);
    }
}
