//! Float results that host CPUs disagree on, made the ones an Arm host
//! gives, so that the emulated GPU computes the same bits on every host.
//!
//! * A NaN an operation makes from numbers (∞ − ∞, 0 × ∞, the logarithm
//!   of a negative) is 0x7FC00000 on Arm and has the sign bit set on x86
//!   (Arm ARM, `FPDefaultNaN`; Intel SDM vol. 1, "QNaN floating-point
//!   indefinite"). The host libraries behind `cos`, `log2` and the like
//!   differ the same way.
//! * Which NaN operand comes through differs too: Arm takes the first
//!   signaling one, else the first quiet one (`FPProcessNaNs`), x86 the
//!   one the compiler happened to put first.
//! * −0 and +0 compare equal, and `f32::min`/`max` may return either; x86
//!   returns one by operand order, Arm's `FMINNM`/`FMAXNM` order −0 below
//!   +0.
//!
//! \[assumption: GM20B's own NaN is the canonical 0x7FC00000, as the Arm
//! host gives for those it makes; the payload of a NaN operand is kept,
//! as this emulator has always done on Arm\]

macro_rules! operations {
    ($float:ty, $bits:ty, $quiet:expr, $default:expr, $nan:ident, $fused:ident, $min:ident, $max:ident) => {
        /// `result` of an operation on `operands`, in Arm's order of
        /// preference: if it is a NaN, the NaN Arm gives.
        #[inline]
        pub(crate) fn $nan(result: $float, operands: &[$float]) -> $float {
            if cfg!(target_arch = "aarch64") || !result.is_nan() {
                return result;
            }
            let signaling = |v: &&$float| v.is_nan() && v.to_bits() & $quiet == 0;
            let operand = operands
                .iter()
                .find(signaling)
                .or_else(|| operands.iter().find(|v| v.is_nan()));
            match operand {
                Some(v) => <$float>::from_bits(v.to_bits() | $quiet),
                None => <$float>::from_bits($default),
            }
        }

        /// `x.mul_add(y, z)`. Arm prefers the addend's NaN to the
        /// factors', and makes its default NaN of 0 × ∞ plus a quiet NaN
        /// (`FPMulAdd`).
        #[inline]
        pub(crate) fn $fused(x: $float, y: $float, z: $float) -> $float {
            let result = x.mul_add(y, z);
            let invalid = (x == 0.0 && y.is_infinite()) || (x.is_infinite() && y == 0.0);
            if !cfg!(target_arch = "aarch64") && invalid && z.is_nan() && z.to_bits() & $quiet != 0
            {
                return <$float>::from_bits($default);
            }
            $nan(result, &[z, x, y])
        }

        /// The lesser operand, −0 below +0; the number if one is a NaN.
        #[inline]
        pub(crate) fn $min(a: $float, b: $float) -> $float {
            if a == 0.0 && b == 0.0 {
                return <$float>::from_bits(a.to_bits() | b.to_bits());
            }
            $nan(a.min(b), &[a, b])
        }

        /// The greater operand, +0 above −0; the number if one is a NaN.
        #[inline]
        pub(crate) fn $max(a: $float, b: $float) -> $float {
            if a == 0.0 && b == 0.0 {
                return <$float>::from_bits(a.to_bits() & b.to_bits());
            }
            $nan(a.max(b), &[a, b])
        }
    };
}

operations!(f32, u32, 1 << 22, 0x7FC0_0000, nan, mul_add, min, max);
operations!(
    f64,
    u64,
    1 << 51,
    0x7FF8_0000_0000_0000,
    nan_f64,
    mul_add_f64,
    min_f64,
    max_f64
);

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    use super::*;

    /// Bits every host must give: what Arm computes.
    #[test]
    fn made_and_passed_nans_are_arms() {
        let (inf, zero) = (black_box(f32::INFINITY), black_box(0.0f32));
        assert_eq!(nan(inf - inf, &[inf, inf]).to_bits(), 0x7FC0_0000);
        assert_eq!(nan(zero * inf, &[zero, inf]).to_bits(), 0x7FC0_0000);
        let minus = black_box(-1.0f32);
        assert_eq!(nan(minus.log2(), &[minus]).to_bits(), 0x7FC0_0000);
        assert_eq!(nan(minus.sqrt(), &[minus]).to_bits(), 0x7FC0_0000);
        assert_eq!(nan(inf.sin(), &[inf]).to_bits(), 0x7FC0_0000);
        // A NaN operand comes through, quieted.
        let payload = black_box(f32::from_bits(0xFF80_0123));
        assert_eq!(nan(payload + 1.0, &[payload, 1.0]).to_bits(), 0xFFC0_0123);
        assert_eq!(mul_add(1.0, 1.0, payload).to_bits(), 0xFFC0_0123);
        assert_eq!(mul_add(zero, inf, 1.0).to_bits(), 0x7FC0_0000);
        assert_eq!(
            mul_add(zero, inf, f32::from_bits(0x7FC0_0456)).to_bits(),
            0x7FC0_0000
        );
        let d = black_box(f64::INFINITY);
        assert_eq!(nan_f64(d - d, &[d, d]).to_bits(), 0x7FF8_0000_0000_0000);
    }

    #[test]
    fn minimum_and_maximum_order_the_zeros_and_skip_quiet_nans() {
        for (a, b) in [(0.0f32, -0.0f32), (-0.0, 0.0)] {
            let (a, b) = (black_box(a), black_box(b));
            assert_eq!(min(a, b).to_bits(), 0x8000_0000);
            assert_eq!(max(a, b).to_bits(), 0);
            assert_eq!(min_f64(a.into(), b.into()).to_bits(), 1 << 63);
            assert_eq!(max_f64(a.into(), b.into()).to_bits(), 0);
        }
        let quiet = black_box(f32::NAN);
        assert_eq!((min(quiet, 2.0), max(2.0, quiet)), (2.0, 2.0));
        assert_eq!((min(3.0, 2.0), max(3.0, 2.0)), (2.0, 3.0));
    }
}
