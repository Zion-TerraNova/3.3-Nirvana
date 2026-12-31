//! Future PoC / experimental algorithm superstructure.
//!
//! This module is intentionally a stub. New governed experiments (e.g. NPU
//! integration, ASIC-hard variants, green-energy proofs) will implement
//! `PowAlgorithm` here without touching the canonical `EkamDeeksha` path.

use zion_l1_types::Hash;

use super::PowAlgorithm;

pub const ALGORITHM_NAME: &str = "poc";

/// Placeholder for future experimental algorithms.
#[derive(Clone, Copy, Debug, Default)]
pub struct PocAlgorithm;

impl PocAlgorithm {
    pub fn new() -> Self {
        Self
    }
}

impl PowAlgorithm for PocAlgorithm {
    fn name(&self) -> &'static str {
        ALGORITHM_NAME
    }

    fn hash(&self, _header: &[u8], _nonce: u64) -> Hash {
        // PoC algorithm is not activated in Mainnet Alpha; return a safely
        // invalid default hash so it never satisfies any target.
        Hash::default()
    }

    /// P0 fail-closed (Masterplan §7.2 B): the inherited default `verify`
    /// compares `Hash::default()` (all zeros) `<= *target`, which returns
    /// `true` for every target — a stub that could accept arbitrary PoC
    /// blocks. PoC is not activated; verification must always be `false`.
    fn verify(&self, _header: &[u8], _nonce: u64, _target: &[u8; 32]) -> bool {
        false
    }

    fn find_nonce(
        &self,
        _header: &[u8],
        _start: u64,
        _limit: u64,
        _target: &[u8; 32],
    ) -> Option<(u64, Hash)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{PocAlgorithm, ALGORITHM_NAME};
    use crate::algorithm::PowAlgorithm;

    #[test]
    fn poc_verify_is_always_fail_closed() {
        let poc = PocAlgorithm::new();
        assert_eq!(poc.name(), ALGORITHM_NAME);
        // Even with the loosest possible target and the hash that would make
        // the inherited default verify() return true.
        for target in [[0u8; 32], [0xffu8; 32]] {
            for nonce in [0, 1, u64::MAX] {
                assert!(!poc.verify(b"poc-header", nonce, &target));
                assert_eq!(
                    poc.hash(b"poc-header", nonce),
                    zion_l1_types::Hash::default()
                );
            }
        }
        assert_eq!(poc.find_nonce(b"poc-header", 0, 1024, &[0xffu8; 32]), None);
    }
}
