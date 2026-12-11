//! Deterministic caller-seeded PRNGs (`SplitMix64` and `Xoshiro256++`) and
//! Box-Muller standard-normal variate generation via `libm`.

use crate::analytics::AnalyticsError;

const TWO_PI: f64 = 2.0 * core::f64::consts::PI;

/// 64-bit mixing generator used exclusively to expand a user `u64` seed into
/// the 256-bit state of [`Xoshiro256PlusPlus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Initializes from caller-supplied `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Generates the next pseudo-random `u64` state transition.
    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Cross-platform bit-exact deterministic PRNG (`Xoshiro256++`) with zero OS entropy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Xoshiro256PlusPlus {
    s: [u64; 4],
}

impl Xoshiro256PlusPlus {
    /// Seeds `Xoshiro256++` deterministically via [`SplitMix64`].
    #[must_use]
    pub fn from_seed(seed: u64) -> Self {
        let mut sm = SplitMix64::new(seed);
        let mut s = [sm.next_u64(), sm.next_u64(), sm.next_u64(), sm.next_u64()];
        if s == [0; 4] {
            s[0] = 0x9E37_79B9_7F4A_7C15;
        }
        Self { s }
    }

    /// Returns the next uniformly distributed `u64`.
    #[inline]
    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[0]
            .wrapping_add(self.s[3])
            .rotate_left(23)
            .wrapping_add(self.s[0]);

        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Generates an open-interval uniform `f64` strictly inside `(0.0, 1.0)`.
    #[inline]
    #[must_use]
    pub fn next_open_unit_f64(&mut self) -> f64 {
        // Use 53 high bits, shifted by +0.5 ULPs so log(u) is always strictly finite.
        let top53 = self.next_u64() >> 11;
        ((top53 as f64) + 0.5) * (1.0 / ((1_u64 << 53) as f64))
    }

    /// Generates an independent pair of standard normal `N(0, 1)` variates via
    /// Box-Muller using pinned `libm` transcendentals (zero `mul_add`).
    ///
    /// # Errors
    /// Returns [`AnalyticsError::NonFiniteResult`] if numerical corruption occurs.
    pub fn next_normal_pair(&mut self) -> Result<(f64, f64), AnalyticsError> {
        let u1 = self.next_open_unit_f64();
        let u2 = self.next_open_unit_f64();
        let r = libm::sqrt(-2.0 * libm::log(u1));
        let theta = TWO_PI * u2;
        let z0 = r * libm::cos(theta);
        let z1 = r * libm::sin(theta);
        if !z0.is_finite() || !z1.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "Box-Muller transform produced non-finite normal variate",
            ));
        }
        Ok((z0, z1))
    }
}
