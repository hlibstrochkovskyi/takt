/// Fast, 100% deterministic SplitMix64 PRNG for cross-thread reproducible generation.
#[derive(Debug, Clone, Copy)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Derives an independent deterministic substream from `(global_seed, entity_id, salt)`.
    #[inline]
    pub fn derived(global_seed: u64, entity_id: u64, salt: u64) -> Self {
        let mut s = global_seed
            ^ entity_id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ salt.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        // One mix step so nearby entity IDs produce completely uncorrelated streams
        s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
        s = (s ^ (s >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        s = (s ^ (s >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Self {
            state: s ^ (s >> 31),
        }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        // 53 bits of precision
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        self.next_f64() as f32
    }

    /// Standard normal `N(0, 1)` via Box-Muller transform.
    #[inline]
    pub fn next_normal_f32(&mut self) -> f32 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = 2.0 * std::f64::consts::PI * u2;
        (r * theta.cos()) as f32
    }
}

/// Samples an index from a strictly non-decreasing cumulative weight slice (`cdf`) using `u in [0, 1)`.
/// Skips any leading zero-weight entries by finding the first cumulative sum strictly greater than `target`.
#[inline]
pub fn sample_cdf(cdf: &[f64], u: f64) -> usize {
    if cdf.is_empty() {
        return 0;
    }
    let total = *cdf.last().unwrap();
    if total <= 0.0 {
        return 0;
    }
    let target = (u.clamp(0.0, 0.999_999_999)) * total;
    let idx = cdf.partition_point(|&v| v <= target);
    idx.min(cdf.len() - 1)
}
