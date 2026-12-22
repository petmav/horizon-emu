//! Scalar arithmetic: field layouts and operations. Unsupported rounding
//! and extended modes fail explicitly rather than approximate them.
use super::*;
use crate::maxwell::float;

#[inline]
pub(super) fn saturate(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}
#[inline]
pub(super) fn flush(v: f32, enabled: bool) -> f32 {
    if enabled && v.is_subnormal() {
        0.0f32.copysign(v)
    } else {
        v
    }
}
#[inline]
fn modify(v: f32, abs: bool, neg: bool) -> f32 {
    let v = if abs { v.abs() } else { v };
    if neg { -v } else { v }
}
/// A binary32 product is exact in binary64, so directed conversion can
/// compare the rounded result to the exact product without approximation.
pub(super) fn round_f64(v: f64, mode: u32) -> f32 {
    let r = v as f32;
    if mode == 0 || v.is_nan() {
        return r;
    }
    let down = mode == 1 || (mode == 3 && v > 0.0);
    let up = mode == 2 || (mode == 3 && v < 0.0);
    if down && (r as f64) > v {
        r.next_down()
    } else if up && (r as f64) < v {
        r.next_up()
    } else {
        r
    }
}
#[inline(always)]
pub(super) fn compare(a: f32, b: f32, c: u32) -> bool {
    let nan = a.is_nan() || b.is_nan();
    match c {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => !nan && a != b,
        6 => a >= b,
        7 => !nan,
        8 => nan,
        9 => nan || a < b,
        10 => nan || a == b,
        11 => nan || a <= b,
        12 => nan || a > b,
        13 => a != b,
        14 => nan || a >= b,
        _ => true,
    }
}
fn icmp(a: u32, b: u32, c: u32, signed: bool) -> bool {
    let (a, b) = if signed {
        (a as i32 as i64, b as i32 as i64)
    } else {
        (a as i64, b as i64)
    };
    match c {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => a != b,
        6 => a >= b,
        _ => true,
    }
}
#[inline(always)]
pub(super) fn boolean(a: bool, b: bool, op: u32) -> bool {
    match op {
        0 => a && b,
        1 => a || b,
        _ => a ^ b,
    }
}
/// `FADD` and `FADD32I` (`wide`) of the word `w`, before saturation.
#[inline]
pub(super) fn fadd(w: u64, wide: bool, a: f32, b: f32) -> f32 {
    let ftz = bit(w, if wide { 55 } else { 44 });
    let x = flush(
        modify(
            a,
            bit(w, if wide { 54 } else { 46 }),
            bit(w, if wide { 56 } else { 48 }),
        ),
        ftz,
    );
    let y = flush(
        modify(
            b,
            bit(w, if wide { 57 } else { 49 }),
            bit(w, if wide { 53 } else { 45 }),
        ),
        ftz,
    );
    flush(float::nan(x + y, &[x, y]), ftz)
}

/// `FMUL` and `FMUL32I` (`wide`) of the word `w`, before saturation.
#[inline]
pub(super) fn fmul(w: u64, wide: bool, a: f32, b: f32) -> f32 {
    let round = if wide { 0 } else { bits(w, 39, 2) };
    let mode = bits(w, if wide { 53 } else { 44 }, 2);
    let scale = if wide { 0 } else { bits(w, 41, 3) };
    let x = flush(modify(a, false, !wide && bit(w, 48)), mode == 1);
    let y = flush(b, mode == 1);
    let v = if mode == 2 && (x == 0.0 || y == 0.0) {
        f64::from(f32::from_bits((x.to_bits() ^ y.to_bits()) & 0x80000000))
    } else {
        f64::from(x) * f64::from(y)
    };
    let scale = [1.0, 0.5, 0.25, 0.125, 8.0, 4.0, 2.0][scale as usize];
    flush(float::nan(round_f64(v * scale, round), &[x, y]), mode == 1)
}

/// `FFMA` and `FFMA32I` (`wide`) of the word `w`, before saturation.
#[inline]
pub(super) fn ffma(w: u64, wide: bool, a: f32, b: f32, c: f32) -> f32 {
    let mode = bits(w, 53, 2);
    let x = flush(
        modify(a, false, bit(w, if wide { 56 } else { 48 })),
        mode == 1,
    );
    let y = flush(b, mode == 1);
    let z = flush(
        modify(c, false, bit(w, if wide { 57 } else { 49 })),
        mode == 1,
    );
    flush(
        if mode == 2 && (x == 0.0 || y == 0.0) {
            z
        } else {
            float::mul_add(x, y, z)
        },
        mode == 1,
    )
}

/// `MUFU` of the word `w`, before saturation; `None` for a suboperation
/// that is not modeled.
#[inline]
pub(super) fn mufu(w: u64, a: f32) -> Option<f32> {
    let x = modify(a, bit(w, 46), bit(w, 48));
    let v = match bits(w, 20, 4) {
        0 => x.cos(),
        1 => x.sin(),
        2 => x.exp2(),
        3 => x.log2(),
        4 => x.recip(),
        5 => x.sqrt().recip(),
        8 => x.sqrt(),
        _ => return None,
    };
    Some(float::nan(v, &[x]))
}

/// The value `IPA` gives at (`x`, `y`), before saturation: of a plane, or
/// of an input that is `constant` its base, times the factor `by`.
#[inline]
pub(super) fn interpolate(plane: &Plane, constant: bool, x: f32, y: f32, by: Option<f32>) -> f32 {
    let add = |a: f32, b: f32| float::nan(a + b, &[a, b]);
    let multiply = |a: f32, b: f32| float::nan(a * b, &[a, b]);
    let value = if constant {
        plane.base
    } else {
        add(
            add(plane.base, multiply(plane.dx, x)),
            multiply(plane.dy, y),
        )
    };
    by.map_or(value, |by| multiply(value, by))
}

/// The operation of an instruction, whatever the form of its operands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Name {
    Mov,
    Mov32i,
    Fadd,
    Fadd32i,
    Fmul,
    Fmul32i,
    Ffma,
    Ffma32i,
    Fmnmx,
    Fset,
    Fsetp,
    Isetp,
    Iset,
    Iadd,
    Iadd32i,
    Lop,
    Lop32i,
    Shl,
    Shr,
    ShfL,
    ShfR,
    Iscadd,
    Iscadd32i,
    Sel,
    F2i,
    I2f,
    I2i,
    F2f,
    Rro,
    Mufu,
}
impl<const L: usize> Machine<'_, L> {
    pub(super) fn execute_alu(&mut self, active: Mask) -> Result<bool, Unmodeled> {
        let (name, form) = match self.op {
            Op::MovR => (Name::Mov, Form::R),
            Op::MovI => (Name::Mov, Form::I),
            Op::MovC => (Name::Mov, Form::C),
            Op::Mov32i => (Name::Mov32i, Form::Imm32),
            Op::FaddR => (Name::Fadd, Form::R),
            Op::FaddI => (Name::Fadd, Form::F),
            Op::FaddC => (Name::Fadd, Form::C),
            Op::Fadd32i => (Name::Fadd32i, Form::Imm32),
            Op::FmulR => (Name::Fmul, Form::R),
            Op::FmulI => (Name::Fmul, Form::F),
            Op::FmulC => (Name::Fmul, Form::C),
            Op::Fmul32i => (Name::Fmul32i, Form::Imm32),
            Op::FfmaR => (Name::Ffma, Form::R),
            Op::FfmaI => (Name::Ffma, Form::F),
            Op::FfmaC => (Name::Ffma, Form::C),
            Op::FfmaRc => (Name::Ffma, Form::Rc),
            Op::Ffma32i => (Name::Ffma32i, Form::Imm32),
            Op::FmnmxR => (Name::Fmnmx, Form::R),
            Op::FmnmxI => (Name::Fmnmx, Form::F),
            Op::FmnmxC => (Name::Fmnmx, Form::C),
            Op::FsetR => (Name::Fset, Form::R),
            Op::FsetI => (Name::Fset, Form::F),
            Op::FsetC => (Name::Fset, Form::C),
            Op::FsetpR => (Name::Fsetp, Form::R),
            Op::FsetpI => (Name::Fsetp, Form::F),
            Op::FsetpC => (Name::Fsetp, Form::C),
            Op::IsetpR => (Name::Isetp, Form::R),
            Op::IsetpI => (Name::Isetp, Form::I),
            Op::IsetpC => (Name::Isetp, Form::C),
            Op::IsetR => (Name::Iset, Form::R),
            Op::IsetI => (Name::Iset, Form::I),
            Op::IsetC => (Name::Iset, Form::C),
            Op::IaddR => (Name::Iadd, Form::R),
            Op::IaddI => (Name::Iadd, Form::I),
            Op::IaddC => (Name::Iadd, Form::C),
            Op::Iadd32i => (Name::Iadd32i, Form::Imm32),
            Op::LopR => (Name::Lop, Form::R),
            Op::LopI => (Name::Lop, Form::I),
            Op::LopC => (Name::Lop, Form::C),
            Op::Lop32i => (Name::Lop32i, Form::Imm32),
            Op::ShlR => (Name::Shl, Form::R),
            Op::ShlI => (Name::Shl, Form::I),
            Op::ShlC => (Name::Shl, Form::C),
            Op::ShrR => (Name::Shr, Form::R),
            Op::ShrI => (Name::Shr, Form::I),
            Op::ShrC => (Name::Shr, Form::C),
            Op::ShfLR => (Name::ShfL, Form::R),
            Op::ShfLI => (Name::ShfL, Form::I),
            Op::ShfRR => (Name::ShfR, Form::R),
            Op::ShfRI => (Name::ShfR, Form::I),
            Op::IscaddR => (Name::Iscadd, Form::R),
            Op::IscaddI => (Name::Iscadd, Form::I),
            Op::IscaddC => (Name::Iscadd, Form::C),
            Op::Iscadd32i => (Name::Iscadd32i, Form::Imm32),
            Op::SelR => (Name::Sel, Form::R),
            Op::SelI => (Name::Sel, Form::I),
            Op::SelC => (Name::Sel, Form::C),
            Op::F2iR => (Name::F2i, Form::R),
            Op::F2iI => (Name::F2i, Form::F),
            Op::F2iC => (Name::F2i, Form::C),
            Op::I2fR => (Name::I2f, Form::R),
            Op::I2fI => (Name::I2f, Form::I),
            Op::I2fC => (Name::I2f, Form::C),
            Op::I2iR => (Name::I2i, Form::R),
            Op::I2iI => (Name::I2i, Form::I),
            Op::I2iC => (Name::I2i, Form::C),
            Op::F2fR => (Name::F2f, Form::R),
            Op::F2fI => (Name::F2f, Form::F),
            Op::F2fC => (Name::F2f, Form::C),
            Op::RroR => (Name::Rro, Form::R),
            Op::RroI => (Name::Rro, Form::F),
            Op::RroC => (Name::Rro, Form::C),
            Op::Mufu => (Name::Mufu, Form::R),
            _ => return Ok(false),
        };
        let w = self.word;
        let rd = bits(w, 0, 8);
        let ra = bits(w, 8, 8);
        self.each(active, |m, l| {
            let a = m.r(l, ra);
            let b = m.b(l, form)?;
            let af = f32::from_bits(a);
            let bf = f32::from_bits(b);
            let mut cc = false;
            let value = match name {
                Name::Mov | Name::Mov32i => {
                    let mask = bits(w, if name == Name::Mov { 39 } else { 12 }, 4);
                    m.require(mask == 15, "partial quad mask")?;
                    b
                }
                Name::Fadd
                | Name::Fmul
                | Name::Ffma
                | Name::Fmnmx
                | Name::Fadd32i
                | Name::Fmul32i
                | Name::Ffma32i => {
                    let wide = form == Form::Imm32;
                    let mut sat = bit(w, if wide { 55 } else { 50 });
                    cc = bit(w, if wide { 52 } else { 47 });
                    let v = match name {
                        Name::Fadd | Name::Fadd32i => {
                            if !wide {
                                m.require(bits(w, 39, 2) == 0, "rounding mode")?;
                            }
                            sat = if wide { false } else { sat };
                            fadd(w, wide, af, bf)
                        }
                        Name::Fmul | Name::Fmul32i => {
                            let mode = bits(w, if wide { 53 } else { 44 }, 2);
                            m.require(mode <= 2, "FMZ encoding")?;
                            m.require(wide || bits(w, 41, 3) < 7, "scale")?;
                            fmul(w, wide, af, bf)
                        }
                        Name::Ffma | Name::Ffma32i => {
                            if !wide {
                                m.require(bits(w, 51, 2) == 0, "rounding mode")?;
                            }
                            m.require(bits(w, 53, 2) <= 2, "FMZ encoding")?;
                            let c = if wide {
                                m.rf(l, rd)
                            } else {
                                f32::from_bits(m.c(l, form)?)
                            };
                            ffma(w, wide, af, bf, c)
                        }
                        _ => {
                            sat = false;
                            let ftz = bit(w, 44);
                            let x = flush(modify(af, bit(w, 46), bit(w, 48)), ftz);
                            let y = flush(modify(bf, bit(w, 49), bit(w, 45)), ftz);
                            if m.src_pred(l, 39) {
                                float::min(x, y)
                            } else {
                                float::max(x, y)
                            }
                        }
                    };
                    (if sat { saturate(v) } else { v }).to_bits()
                }
                Name::Mufu => {
                    let Some(v) = mufu(w, af) else {
                        return m.fail(&format!("suboperation {}", bits(w, 20, 4)));
                    };
                    (if bit(w, 50) { saturate(v) } else { v }).to_bits()
                }
                // RRO is a range-reduction hint: CPU transcendental operations perform
                // their own reduction.
                Name::Rro => modify(bf, bit(w, 49), bit(w, 45)).to_bits(),
                Name::Fsetp | Name::Fset | Name::Isetp | Name::Iset => {
                    let fp = matches!(name, Name::Fsetp | Name::Fset);
                    let pred = matches!(name, Name::Fsetp | Name::Isetp);
                    let bop = bits(w, 45, 2);
                    m.require(bop < 3, "boolean operation")?;
                    let test = if fp {
                        let x = modify(af, bit(w, if pred { 7 } else { 54 }), bit(w, 43));
                        let y = modify(bf, bit(w, 44), bit(w, if pred { 6 } else { 53 }));
                        let ftz = bit(w, if pred { 47 } else { 55 });
                        compare(flush(x, ftz), flush(y, ftz), bits(w, 48, 4))
                    } else {
                        m.require(!bit(w, 43), "extended comparison")?;
                        icmp(a, b, bits(w, 49, 3), bit(w, 48))
                    };
                    let p = m.src_pred(l, 39);
                    let result = boolean(test, p, bop);
                    if pred {
                        m.set_pred(l, bits(w, 3, 3), result);
                        m.set_pred(l, bits(w, 0, 3), boolean(!test, p, bop));
                        return Ok(());
                    }
                    cc = bit(w, 47);
                    if result {
                        if bit(w, if fp { 52 } else { 44 }) {
                            1f32.to_bits()
                        } else {
                            u32::MAX
                        }
                    } else {
                        0
                    }
                }
                Name::Iadd | Name::Iadd32i | Name::Iscadd | Name::Iscadd32i => {
                    let wide = form == Form::Imm32;
                    let shift = matches!(name, Name::Iscadd | Name::Iscadd32i);
                    let mut a = if shift {
                        a.wrapping_shl(bits(w, if wide { 53 } else { 39 }, 5))
                    } else {
                        a
                    };
                    let mut b = b;
                    let mode = if shift && wide {
                        0
                    } else {
                        bits(w, if wide { 55 } else { 48 }, 2)
                    };
                    let extended = !shift && bit(w, if wide { 53 } else { 43 });
                    let mut carry = if extended {
                        u32::from(m.lanes[l].cc & CC_C != 0)
                    } else {
                        0
                    };
                    match mode {
                        1 => {
                            b = !b;
                            carry += u32::from(!extended)
                        }
                        2 => {
                            a = !a;
                            carry += u32::from(!extended)
                        }
                        3 => carry += 1,
                        _ => {}
                    };
                    m.require(shift || !bit(w, if wide { 54 } else { 50 }), "SAT")?;
                    let sum = u64::from(a) + u64::from(b) + u64::from(carry);
                    let v = sum as u32;
                    let flags = (u8::from(v == 0 && (!extended || m.lanes[l].cc & CC_Z != 0))
                        * CC_Z)
                        | (u8::from(v >> 31 != 0) * CC_S)
                        | (u8::from(sum >> 32 != 0) * CC_C)
                        | (u8::from((!(a ^ b) & (a ^ v)) >> 31 != 0) * CC_O);
                    if bit(w, if wide { 52 } else { 47 }) {
                        m.lanes[l].cc = flags;
                    }
                    v
                }
                Name::Lop | Name::Lop32i => {
                    let wide = form == Form::Imm32;
                    m.require(!bit(w, if wide { 57 } else { 43 }), "X")?;
                    let a = if bit(w, if wide { 55 } else { 39 }) {
                        !a
                    } else {
                        a
                    };
                    let b = if bit(w, if wide { 56 } else { 40 }) {
                        !b
                    } else {
                        b
                    };
                    let v = match bits(w, if wide { 53 } else { 41 }, 2) {
                        0 => a & b,
                        1 => a | b,
                        2 => a ^ b,
                        _ => b,
                    };
                    if !wide {
                        let p = match bits(w, 44, 2) {
                            0 => false,
                            1 => true,
                            2 => v == 0,
                            _ => v != 0,
                        };
                        m.set_pred(l, bits(w, 48, 3), p);
                    }
                    cc = bit(w, if wide { 52 } else { 47 });
                    v
                }
                Name::Shl | Name::Shr => {
                    m.require(
                        bits(w, 43, if name == Name::Shl { 1 } else { 2 }) == 0,
                        "extended shift",
                    )?;
                    let n = if bit(w, 39) { b & 31 } else { b.min(32) };
                    let a = if name == Name::Shr && bit(w, 40) {
                        a.reverse_bits()
                    } else {
                        a
                    };
                    cc = bit(w, 47);
                    if name == Name::Shl {
                        a.checked_shl(n).unwrap_or(0)
                    } else if bit(w, 48) {
                        ((a as i32) >> n.min(31)) as u32
                    } else {
                        a.checked_shr(n).unwrap_or(0)
                    }
                }
                // Funnel shift of the 64-bit value C:A (C register 39-46
                // the high word): left gives the high word of the shifted
                // value, right the low word. Shift count B (register
                // 20-27, or the 6-bit immediate at 20), maximum shift
                // bits 38:37 (0 32, 2 64 unsigned, 3 64 signed), wrap bit
                // 50: the count masked to the maximum minus one instead of
                // clamped to the maximum.
                Name::ShfL | Name::ShfR => {
                    m.require(bits(w, 48, 2) == 0, "extended funnel shift")?;
                    let maximum = bits(w, 37, 2);
                    m.require(maximum != 1, "maximum shift 1")?;
                    let limit = if maximum == 0 { 32 } else { 64 };
                    let count = if form == Form::I { bits(w, 20, 6) } else { b };
                    let n = if bit(w, 50) {
                        count & (limit - 1)
                    } else {
                        count.min(limit)
                    };
                    let high = m.r(l, bits(w, 39, 8));
                    let packed = u64::from(high) << 32 | u64::from(a);
                    cc = bit(w, 47);
                    if name == Name::ShfL {
                        (packed.checked_shl(n).unwrap_or(0) >> 32) as u32
                    } else if maximum == 3 {
                        ((packed as i64) >> n.min(63)) as u32
                    } else {
                        packed.checked_shr(n).unwrap_or(0) as u32
                    }
                }
                Name::Sel => {
                    if m.src_pred(l, 39) {
                        a
                    } else {
                        b
                    }
                }
                Name::F2i | Name::F2f => {
                    m.require(bits(w, 10, 2) == 2, "source format")?;
                    m.require(!bit(w, 41), "high half")?;
                    cc = bit(w, 47);
                    let x = flush(modify(bf, bit(w, 49), bit(w, 45)), bit(w, 44));
                    let round = bits(w, 39, 2);
                    let rounded = match round {
                        0 => x.round_ties_even(),
                        1 => x.floor(),
                        2 => x.ceil(),
                        _ => x.trunc(),
                    };
                    if name == Name::F2f {
                        m.require(bits(w, 8, 2) == 2, "destination format")?;
                        let v = if bit(w, 42) { rounded } else { x };
                        (if bit(w, 50) { saturate(v) } else { v }).to_bits()
                    } else {
                        match bits(w, 8, 2) | (bits(w, 12, 1) << 2) {
                            1 => rounded as u16 as u32,
                            2 => rounded as u32,
                            5 => rounded as i16 as i32 as u32,
                            6 => rounded as i32 as u32,
                            v => return m.fail(&format!("destination format {v}")),
                        }
                    }
                }
                Name::I2f => {
                    m.require(bits(w, 8, 2) == 2, "destination format")?;
                    let fmt = bits(w, 10, 2) | (bits(w, 13, 1) << 2);
                    let selection = bits(w, 41, 2);
                    m.require(
                        (fmt & 3) != 2 || selection == 0,
                        "byte selector with 32-bit source",
                    )?;
                    let value = b >> (selection * 8);
                    let mut x = match fmt {
                        0 => value as u8 as f64,
                        1 => value as u16 as f64,
                        2 => value as f64,
                        4 => value as i8 as f64,
                        5 => value as i16 as f64,
                        6 => value as i32 as f64,
                        v => return m.fail(&format!("source format {v}")),
                    };
                    cc = bit(w, 47);
                    if bit(w, 49) {
                        x = x.abs();
                    }
                    if bit(w, 45) {
                        x = -x;
                    }
                    round_f64(x, bits(w, 39, 2)).to_bits()
                }
                // Integer to integer: source format bits 11:10 with signed
                // bit 13, byte selector 42:41, |b| bit 49, -b bit 45, as
                // `I2F`; destination format bits 9:8 with signed bit 12,
                // saturate bit 50. The source is
                // extended per its format, then negated or made absolute
                // (wrapping, as 32-bit integer arithmetic does), then, with
                // SAT, clamped to the destination's range. Only 32-bit
                // destinations are modeled: how a narrower one is stored
                // (truncated or extended) is not established here.
                Name::I2i => {
                    let destination = bits(w, 8, 2) | (bits(w, 12, 1) << 2);
                    m.require(destination & 3 == 2, "destination narrower than 32 bits")?;
                    // The condition code takes zero and sign of the
                    // result.
                    cc = bit(w, 47);
                    let fmt = bits(w, 10, 2) | (bits(w, 13, 1) << 2);
                    let selection = bits(w, 41, 2);
                    m.require(
                        (fmt & 3) != 2 || selection == 0,
                        "byte selector with 32-bit source",
                    )?;
                    let value = b >> (selection * 8);
                    let mut x: i64 = match fmt {
                        0 => value as u8 as i64,
                        1 => value as u16 as i64,
                        2 => value as i64,
                        4 => value as i8 as i64,
                        5 => value as i16 as i64,
                        6 => value as i32 as i64,
                        v => return m.fail(&format!("source format {v}")),
                    };
                    if bit(w, 49) {
                        x = x.abs();
                    }
                    if bit(w, 45) {
                        x = -x;
                    }
                    if bit(w, 50) {
                        x = if destination == 6 {
                            x.clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                        } else {
                            x.clamp(0, i64::from(u32::MAX))
                        };
                    }
                    x as u32
                }
            };
            m.set(l, rd, value);
            if cc {
                let floating = matches!(
                    name,
                    Name::Fadd
                        | Name::Fadd32i
                        | Name::Fmul
                        | Name::Fmul32i
                        | Name::Ffma
                        | Name::Ffma32i
                        | Name::Fmnmx
                        | Name::F2f
                        | Name::I2f
                );
                let (zero, negative) = if floating {
                    let f = f32::from_bits(value);
                    (f == 0.0, f < 0.0)
                } else {
                    (value == 0, value >> 31 != 0)
                };
                m.lanes[l].cc = (m.lanes[l].cc & (CC_C | CC_O))
                    | (u8::from(zero) * CC_Z)
                    | (u8::from(negative) * CC_S);
            }
            Ok(())
        })?;
        Ok(true)
    }
}
