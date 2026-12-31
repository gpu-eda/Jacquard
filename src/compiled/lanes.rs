// SPDX-License-Identifier: Apache-2.0
//! How a slot holds a signal.
//!
//! Without X, all 64 bits of a slot are the signal's value. With X, a slot has three
//! lanes:
//!
//! | Bits | Lane | Known 0 | Known 1 | X |
//! |---|---|---|---|---|
//! | 56–63 | can be 1 | 0 | 1 | 1 |
//! | 8–55 | value | 0 | 1 | what a run without X would have |
//! | 0–7 | is surely 1 | 0 | 1 | 0 |
//!
//! A known signal looks the same either way. An AND of two slots is right in each
//! lane, and a known 0 hides an X. To invert, swap the outer lanes by reversing the
//! bytes, then flip every bit: a signal can be 0 unless it's surely 1.
//!
//! The value lane matters because a RAM's address and enables are used even when
//! they are X, as on the GPU backends.

const CAN_BE_1: u64 = 0xFF << 56;
const SURELY_1: u64 = 0xFF;
/// A bit of the value lane.
const VALUE_BIT: u32 = 32;

/// A known signal.
pub fn known(value: bool) -> u64 {
    (value as u64).wrapping_neg()
}

/// A signal that is X if `x` is set.
pub fn signal(value: bool, x: bool) -> u64 {
    if x {
        known(value) & !SURELY_1 | CAN_BE_1
    } else {
        known(value)
    }
}

pub fn value(slot: u64) -> bool {
    slot >> VALUE_BIT & 1 != 0
}

pub fn is_x(slot: u64) -> bool {
    (slot >> 56 ^ slot) & 1 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gates_follow_the_rules_for_x() {
        let all = [(false, false), (true, false), (false, true), (true, true)];
        for (a, ax) in all {
            let slot = signal(a, ax);
            assert_eq!((value(slot), is_x(slot)), (a, ax));
            assert_eq!(!slot.swap_bytes(), signal(!a, ax));
            for (b, bx) in all {
                // The GPU kernels' rule for the X bit of an AND.
                let x = (ax | bx) & (a | ax) & (b | bx);
                assert_eq!(slot & signal(b, bx), signal(a & b, x));
            }
        }
    }
}
