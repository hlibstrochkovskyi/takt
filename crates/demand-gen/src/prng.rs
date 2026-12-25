/// SplitMix64 random number generator. Every traveller gets a stream of their own, so results do
/// not depend on the number of threads.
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

/// Items that are drawn in proportion to their weight.
#[derive(Debug, Clone)]
pub struct Weighted<T> {
    items: Vec<T>,
    cumulative: Vec<f64>,
}

impl<T> Default for Weighted<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            cumulative: Vec::new(),
        }
    }
}

impl<T: Copy> Weighted<T> {
    /// Adds an item. Items without weight are ignored.
    pub fn push(&mut self, item: T, weight: f64) {
        if weight > 0.0 {
            self.items.push(item);
            self.cumulative.push(self.total() + weight);
        }
    }

    pub fn total(&self) -> f64 {
        self.cumulative.last().copied().unwrap_or(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn draw(&self, rng: &mut SplitMix64) -> Option<T> {
        let target = rng.next_f64() * self.total();
        let i = self.cumulative.partition_point(|&sum| sum <= target);
        self.items.get(i).or(self.items.last()).copied()
    }

    /// The items with their weights.
    pub fn iter(&self) -> impl Iterator<Item = (T, f64)> + '_ {
        let before = std::iter::once(0.0).chain(self.cumulative.iter().copied());
        self.items
            .iter()
            .zip(self.cumulative.iter().zip(before))
            .map(|(&item, (&sum, before))| (item, sum - before))
    }
}

impl<T: Copy> FromIterator<(T, f64)> for Weighted<T> {
    fn from_iter<I: IntoIterator<Item = (T, f64)>>(iter: I) -> Self {
        let mut weighted = Self::default();
        for (item, weight) in iter {
            weighted.push(item, weight);
        }
        weighted
    }
}
