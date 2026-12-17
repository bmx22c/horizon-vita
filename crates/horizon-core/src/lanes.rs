//! Four `f32` lanes for kernels written lane by lane.
//!
//! LLVM never vectorizes floating-point loops for 32-bit ARM on its own: NEON flushes subnormal
//! numbers to zero, which IEEE scalar code does not. On the PS Vita (Cortex-A9, NEON) every such loop
//! therefore ran one value at a time. [`F4`] is a NEON register there (`core::simd`, nightly, which the
//! Vita build uses) and a plain array elsewhere, where the vectorizer already makes SIMD of it.
//!
//! Each lane runs the same IEEE operations, in the same order, as the scalar code it replaces; NEON
//! rounds to nearest like the scalar unit. The one difference is NEON's flush to zero: a value below
//! 2^-126 (about 1.2e-38) in an input or a result counts as zero. A noise or density value that small
//! has no effect on a block, so terrain stays the PC's and vanilla's.

/// Whether a bulk loop takes its four-lane path: where [`F4`] is a SIMD register, or with the
/// `force-lanes` feature (arrays) to check those paths on a PC.
pub const SIMD: bool = cfg!(any(
    all(target_arch = "arm", target_feature = "neon"),
    feature = "force-lanes"
));

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
use core::simd::{
    Select,
    cmp::{SimdPartialEq, SimdPartialOrd},
};
#[cfg(all(target_arch = "arm", target_feature = "neon"))]
type Inner = core::simd::Simd<f32, 4>;
#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
type Inner = [f32; 4];

/// Four `f32` lanes: see the module.
#[derive(Clone, Copy, Debug)]
pub struct F4(Inner);

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
// Named as the scalar operations they replace, used as plain functions (`F4::add`).
#[allow(clippy::should_implement_trait)]
impl F4 {
    #[inline(always)]
    pub fn new(lanes: [f32; 4]) -> Self {
        Self(Inner::from_array(lanes))
    }
    #[inline(always)]
    pub fn splat(value: f32) -> Self {
        Self(Inner::splat(value))
    }
    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        self.0.to_array()
    }
    #[inline(always)]
    pub fn add(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
    #[inline(always)]
    pub fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }
    #[inline(always)]
    pub fn mul(self, other: Self) -> Self {
        Self(self.0 * other.0)
    }
    /// Lane by lane, `if self == value { then } else { otherwise }`.
    #[inline(always)]
    pub fn when_eq(self, value: f32, then: Self, otherwise: Self) -> Self {
        Self(
            self.0
                .simd_eq(Inner::splat(value))
                .select(then.0, otherwise.0),
        )
    }
    /// Lane by lane, `if other < self { other } else { self }`.
    #[inline(always)]
    pub fn min_bulk(self, other: Self) -> Self {
        Self(other.0.simd_lt(self.0).select(other.0, self.0))
    }
    /// Lane by lane, `if other > self { other } else { self }`.
    #[inline(always)]
    pub fn max_bulk(self, other: Self) -> Self {
        Self(other.0.simd_gt(self.0).select(other.0, self.0))
    }
}

#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
// Named as the scalar operations they replace, used as plain functions (`F4::add`).
#[allow(clippy::should_implement_trait)]
impl F4 {
    #[inline(always)]
    pub fn new(lanes: [f32; 4]) -> Self {
        Self(lanes)
    }
    #[inline(always)]
    pub fn splat(value: f32) -> Self {
        Self([value; 4])
    }
    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        self.0
    }
    #[inline(always)]
    pub fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] + other.0[i]))
    }
    #[inline(always)]
    pub fn sub(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] - other.0[i]))
    }
    #[inline(always)]
    pub fn mul(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] * other.0[i]))
    }
    /// Lane by lane, `if self == value { then } else { otherwise }`.
    #[inline(always)]
    pub fn when_eq(self, value: f32, then: Self, otherwise: Self) -> Self {
        Self(std::array::from_fn(|i| {
            if self.0[i] == value {
                then.0[i]
            } else {
                otherwise.0[i]
            }
        }))
    }
    /// Lane by lane, `if other < self { other } else { self }`.
    #[inline(always)]
    pub fn min_bulk(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| {
            if other.0[i] < self.0[i] {
                other.0[i]
            } else {
                self.0[i]
            }
        }))
    }
    /// Lane by lane, `if other > self { other } else { self }`.
    #[inline(always)]
    pub fn max_bulk(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| {
            if other.0[i] > self.0[i] {
                other.0[i]
            } else {
                self.0[i]
            }
        }))
    }
}

impl F4 {
    #[inline(always)]
    pub fn load(values: &[f32]) -> Self {
        Self::new([values[0], values[1], values[2], values[3]])
    }
    #[inline(always)]
    pub fn store(self, out: &mut [f32]) {
        out[..4].copy_from_slice(&self.to_array());
    }
}

/// `left[i] = scalar(left[i], right[i])` over the shorter of the two, four lanes at a time
/// through `lanes` where [`SIMD`] holds; `lanes` must run `scalar`'s operations on each lane.
#[inline(always)]
pub fn zip_apply(
    left: &mut [f32],
    right: &[f32],
    lanes: impl Fn(F4, F4) -> F4,
    scalar: impl Fn(f32, f32) -> f32,
) {
    let len = left.len().min(right.len());
    let (left, right) = (&mut left[..len], &right[..len]);
    let mut done = 0;
    if SIMD {
        let (quads, _) = left.as_chunks_mut::<4>();
        let (right_quads, _) = right.as_chunks::<4>();
        for (quad, right) in quads.iter_mut().zip(right_quads) {
            *quad = lanes(F4::new(*quad), F4::new(*right)).to_array();
        }
        done = len / 4 * 4;
    }
    for (value, &right) in left[done..].iter_mut().zip(&right[done..]) {
        *value = scalar(*value, right);
    }
}

/// `values[i] = scalar(values[i])`, four lanes at a time through `lanes` where [`SIMD`] holds.
#[inline(always)]
pub fn map(values: &mut [f32], lanes: impl Fn(F4) -> F4, scalar: impl Fn(f32) -> f32) {
    let mut done = 0;
    if SIMD {
        let (quads, _) = values.as_chunks_mut::<4>();
        for quad in quads.iter_mut() {
            *quad = lanes(F4::new(*quad)).to_array();
        }
        done = values.len() / 4 * 4;
    }
    for value in &mut values[done..] {
        *value = scalar(*value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(seed: u32, len: usize) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1 << 20) as f32 - 8.0
            })
            .collect()
    }

    /// The four-lane path gives each value what the scalar operation gives, tails included.
    #[test]
    fn lanes_match_scalar() {
        for len in [0, 1, 3, 4, 5, 8, 13, 64, 67] {
            let left = values(1, len);
            let right = values(2, len);
            type Op = (fn(F4, F4) -> F4, fn(f32, f32) -> f32);
            let ops: [Op; 5] = [
                (F4::add, |a, b| a + b),
                (F4::sub, |a, b| a - b),
                (F4::mul, |a, b| a * b),
                (F4::min_bulk, |a, b| if b < a { b } else { a }),
                (F4::max_bulk, |a, b| if b > a { b } else { a }),
            ];
            for (lanes, scalar) in ops {
                let mut lane_out = left.clone();
                let (quads, _) = lane_out.as_chunks_mut::<4>();
                for (quad, r) in quads.iter_mut().zip(right.as_chunks::<4>().0) {
                    *quad = lanes(F4::new(*quad), F4::new(*r)).to_array();
                }
                for i in len / 4 * 4..len {
                    lane_out[i] = scalar(lane_out[i], right[i]);
                }
                let mut via_zip = left.clone();
                zip_apply(&mut via_zip, &right, lanes, scalar);
                let expected: Vec<u32> = left
                    .iter()
                    .zip(&right)
                    .map(|(&a, &b)| scalar(a, b).to_bits())
                    .collect();
                assert_eq!(
                    lane_out.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(
                    via_zip.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }
}
