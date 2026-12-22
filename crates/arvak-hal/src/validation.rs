//! Validation helpers shared by backend adapters.

use arvak_ir::Circuit;

use crate::backend::ValidationResult;
use crate::capability::Capabilities;

/// Reject a circuit containing classical feed-forward (`if`/`else` blocks)
/// on a backend that does not advertise
/// [`FEATURE_DYNAMIC_CIRCUITS`](crate::capability::FEATURE_DYNAMIC_CIRCUITS).
///
/// Returns `Some(Invalid)` with a reason naming the backend, or `None` if
/// the circuit has no blocks or the backend supports them. Every adapter's
/// `validate()` calls this first, so `submit()` (which must validate, HAL
/// Contract v2 §3.3 rule 4) can never run a block unconditionally.
pub fn check_dynamic_circuits(circuit: &Circuit, caps: &Capabilities) -> Option<ValidationResult> {
    if circuit.has_control_flow() && !caps.supports_dynamic_circuits() {
        Some(ValidationResult::Invalid {
            reasons: vec![format!(
                "circuit contains classical feed-forward (if/else) but backend '{}' does not \
                 support dynamic circuits",
                caps.name
            )],
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::{ClbitId, Condition, QubitId};

    fn ff_circuit() -> Circuit {
        let mut c = Circuit::with_size("ff", 1, 1);
        c.measure(QubitId(0), ClbitId(0)).unwrap();
        c.if_then(Condition::bit(ClbitId(0), true), |b| {
            b.x(QubitId(0))?;
            Ok(())
        })
        .unwrap();
        c
    }

    #[test]
    fn blocks_rejected_without_feature() {
        let caps = Capabilities::iqm("garnet", 20);
        assert!(!caps.supports_dynamic_circuits());
        match check_dynamic_circuits(&ff_circuit(), &caps) {
            Some(ValidationResult::Invalid { reasons }) => {
                assert!(reasons[0].contains("dynamic circuits"), "{reasons:?}");
                assert!(reasons[0].contains("garnet"), "{reasons:?}");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn blocks_accepted_with_feature_and_plain_circuits_always() {
        let mut caps = Capabilities::simulator(5);
        assert!(check_dynamic_circuits(&ff_circuit(), &caps).is_some());
        caps.features.push(crate::FEATURE_DYNAMIC_CIRCUITS.into());
        assert!(check_dynamic_circuits(&ff_circuit(), &caps).is_none());
        let plain = Circuit::bell().unwrap();
        assert!(check_dynamic_circuits(&plain, &Capabilities::iqm("g", 20)).is_none());
    }
}
