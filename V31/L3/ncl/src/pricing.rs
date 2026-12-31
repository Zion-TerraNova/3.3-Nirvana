use crate::error::{NclError, NclResult};
use crate::types::ComputeBackend;

/// Flowers per ZION. NCL money fields use the canonical 6-decimal unit.
pub const FLOWERS_PER_ZION: u64 = 1_000_000;

/// Default base price per compute unit: 10,000 flowers = 0.01 ZION.
pub const DEFAULT_BASE_PRICE_FLOWERS: u64 = 10_000;

const MULTIPLIER_SCALE: u128 = 10_000;

/// Pricing engine for NCL compute jobs.
pub struct PricingEngine {
    /// Base price per compute unit in flowers (6 decimals).
    pub base_price: u64,
    /// Integer basis-point multipliers (10,000 = 1.0x). No monetary `f64` math.
    multipliers: Vec<(ComputeBackend, u64)>,
}

impl PricingEngine {
    pub fn new(base_price: u64) -> Self {
        Self {
            base_price,
            multipliers: vec![
                (ComputeBackend::Wasm, 5_000),
                (ComputeBackend::TfLite, 10_000),
                (ComputeBackend::OnnxRuntime, 15_000),
                (ComputeBackend::Custom, 20_000),
            ],
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_BASE_PRICE_FLOWERS)
    }

    /// Calculate price for a job based on backend and estimated compute units.
    ///
    /// This compatibility wrapper saturates on overflow. Call
    /// [`Self::try_calculate_price`] when the caller must reject an overflowing
    /// reward instead of receiving `u64::MAX`.
    pub fn calculate_price(&self, backend: ComputeBackend, compute_units: u64) -> u64 {
        self.try_calculate_price(backend, compute_units)
            .unwrap_or(u64::MAX)
            .max(1)
    }

    /// Checked integer-only price calculation.
    pub fn try_calculate_price(
        &self,
        backend: ComputeBackend,
        compute_units: u64,
    ) -> NclResult<u64> {
        let multiplier_bps = self
            .multipliers
            .iter()
            .find(|(candidate, _)| *candidate == backend)
            .map(|(_, multiplier)| *multiplier)
            .unwrap_or(10_000);

        let scaled = u128::from(self.base_price)
            .checked_mul(u128::from(multiplier_bps))
            .and_then(|value| value.checked_mul(u128::from(compute_units)))
            .ok_or_else(|| {
                NclError::ArithmeticOverflow(format!(
                    "price overflow for backend {backend} and {compute_units} compute units"
                ))
            })?;

        let flowers = scaled / MULTIPLIER_SCALE;
        u64::try_from(flowers.max(1)).map_err(|_| {
            NclError::ArithmeticOverflow(format!("price exceeds u64 flowers: {flowers}"))
        })
    }

    /// NCL fee split: 10% protocol fee, 90% to worker.
    pub fn split_reward(&self, reward: u64) -> (u64, u64) {
        let protocol_fee = reward / 10; // 10%
        let worker_reward = reward - protocol_fee;
        (worker_reward, protocol_fee)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pricing_basic_uses_six_decimal_flowers() {
        let engine = PricingEngine::with_defaults();
        assert_eq!(engine.base_price, 10_000);
        assert_eq!(
            engine.calculate_price(ComputeBackend::OnnxRuntime, 1),
            15_000
        );
        assert_eq!(engine.calculate_price(ComputeBackend::TfLite, 1), 10_000);
        assert_eq!(engine.calculate_price(ComputeBackend::Custom, 1), 20_000);
        assert_eq!(engine.calculate_price(ComputeBackend::Wasm, 1), 5_000);
    }

    #[test]
    fn test_pricing_wasm_cheaper() {
        let engine = PricingEngine::with_defaults();
        let wasm = engine.calculate_price(ComputeBackend::Wasm, 1);
        let onnx = engine.calculate_price(ComputeBackend::OnnxRuntime, 1);
        assert!(wasm < onnx);
    }

    #[test]
    fn test_pricing_scales_with_units() {
        let engine = PricingEngine::with_defaults();
        let p1 = engine.calculate_price(ComputeBackend::OnnxRuntime, 1);
        let p10 = engine.calculate_price(ComputeBackend::OnnxRuntime, 10);
        assert_eq!(p10, p1 * 10);
    }

    #[test]
    fn test_pricing_zero_units_still_costs_one_flower() {
        let engine = PricingEngine::with_defaults();
        assert_eq!(engine.calculate_price(ComputeBackend::Wasm, 0), 1);
    }

    #[test]
    fn test_pricing_overflow_is_checked() {
        let engine = PricingEngine::new(u64::MAX);
        assert!(matches!(
            engine.try_calculate_price(ComputeBackend::Custom, u64::MAX),
            Err(NclError::ArithmeticOverflow(_))
        ));
        assert_eq!(
            engine.calculate_price(ComputeBackend::Custom, u64::MAX),
            u64::MAX
        );
    }

    #[test]
    fn test_split_reward() {
        let engine = PricingEngine::with_defaults();
        let (worker, protocol) = engine.split_reward(1_000_000); // 1 ZION (6-decimal)
        assert_eq!(worker, 900_000);
        assert_eq!(protocol, 100_000);
    }

    #[test]
    fn test_split_reward_small() {
        let engine = PricingEngine::with_defaults();
        let (worker, protocol) = engine.split_reward(5);
        // 5 / 10 = 0 protocol, 5 worker
        assert_eq!(worker + protocol, 5);
    }
}
