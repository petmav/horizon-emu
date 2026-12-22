//! Pixel programs worked out before a draw.
//!
//! A pixel program of a user interface interpolates, samples a texture,
//! and scales and adds constants: a dozen instructions, or a thousand of
//! which the constants of the draw choose a few dozen. Decoding those
//! again for every quad takes many times as long as what they compute.
//! [`Prepared`] is such a program with everything that is the same for all
//! quads of a draw settled once (operands, modes, constant buffer words,
//! texture handles, the outcome of whatever depends on nothing else, and
//! so most branches), its steps then run on the four lanes together.
//!
//! The program is followed from its start as a lane would. Each write of
//! a register, predicate or condition code is a value of its own, so what
//! a value depends on is known; one that depends on constants only is
//! computed then and there, by the interpreter. A branch that depends on
//! the pixel splits the rest in two [`Block`]s, and a quad whose lanes do
//! not agree about it is one for the interpreter.
//!
//! The interpreter stays the definition of what a program does:
//!
//! * Where a program comes to an instruction, or a field of one, that is
//!   not listed here, or that the interpreter would refuse, the quad is
//!   run by the interpreter from the start. Prepared programs store
//!   nothing in memory, so nothing happens twice.
//! * The steps do the same IEEE operations in the same order. Where one
//!   gives a NaN, whose bits hosts disagree on, the step is done again by
//!   the interpreter's own function for the instruction ([`super::alu`]).
//! * The rarer instructions are executed by the interpreter's code, on the
//!   registers they read ([`Step::Other`]).
//! * [`Shading::Checked`] runs both for every quad of a draw and refuses
//!   the draw if a bit of their outputs differs.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use super::super::super::sampling::Lod;
use super::*;

/// How pixel programs run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shading {
    /// Prepared where possible, else interpreted.
    Prepared,
    /// All interpreted: the reference.
    Interpreted,
    /// Prepared where possible and interpreted as well; a difference
    /// refuses the draw.
    Checked,
}

static SHADING: AtomicU8 = AtomicU8::new(Shading::Prepared as u8);

/// Selects how the software renderer runs the pixel programs of draws from
/// now on.
pub fn select_shading(shading: Shading) {
    SHADING.store(shading as u8, Ordering::Relaxed);
}

pub(crate) fn shading() -> Shading {
    match SHADING.load(Ordering::Relaxed) {
        0 => Shading::Prepared,
        1 => Shading::Interpreted,
        _ => Shading::Checked,
    }
}

/// Whether two runs of a program put out the same bits.
pub(crate) fn same_outputs(a: &[FragmentOutput; 4], b: &[FragmentOutput; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| {
        a.colors.map(|color| color.map(f32::to_bits))
            == b.colors.map(|color| color.map(f32::to_bits))
            && a.depth.map(f32::to_bits) == b.depth.map(f32::to_bits)
            && a.discarded == b.discarded
    })
}

/// Draws whose pixel program was prepared, and draws whose was not though
/// it was to be.
static DRAWS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// How many draws of the software renderer had their pixel program
/// prepared, and how many were left to the interpreter.
pub fn prepared_draws() -> [u64; 2] {
    std::array::from_fn(|i| DRAWS[i].load(Ordering::Relaxed))
}

/// The value of a register in the four lanes.
type Value = [u32; 4];

/// The values of a program: constants, then what each step writes; and
/// where [`Step::Other`] is executed.
pub(crate) struct Values<'e> {
    values: Vec<Value>,
    machine: Option<Box<Machine<'e, 4>>>,
}

/// Index of a value. Each write of a register is one of its own, so none
/// has to be cleared between quads.
type Slot = u16;

/// An operand with its modifiers: `|v|` clears the sign, `-v` turns it.
#[derive(Debug, Clone, Copy)]
struct Operand {
    slot: Slot,
    and: u32,
    xor: u32,
}

/// What the interpreter's function for an instruction takes besides
/// values.
#[derive(Debug, Clone, Copy)]
struct Form32 {
    word: u64,
    /// The `32I` form.
    wide: bool,
}

/// How the lanes of a step are computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arithmetic {
    /// Together, rounded to nearest.
    Nearest,
    /// Together, the product rounded toward zero.
    TowardZero,
    /// One by one by the interpreter's function: the rarer modes.
    Scalar,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Interpolate {
        to: Slot,
        attribute: u8,
        /// Factor of MULTIPLY.
        by: Option<Slot>,
        constant: bool,
        centroid: bool,
        saturate: bool,
    },
    Add {
        to: Slot,
        x: Operand,
        y: Operand,
        flush: bool,
        saturate: bool,
        form: Form32,
        a: Slot,
        b: Slot,
    },
    Multiply {
        how: Arithmetic,
        to: Slot,
        x: Operand,
        y: Operand,
        flush: bool,
        saturate: bool,
        form: Form32,
        a: Slot,
        b: Slot,
    },
    MultiplyAdd {
        how: Arithmetic,
        to: Slot,
        x: Operand,
        y: Operand,
        z: Operand,
        flush: bool,
        saturate: bool,
        form: Form32,
        a: Slot,
        b: Slot,
        c: Slot,
    },
    Function {
        to: Slot,
        x: Slot,
        saturate: bool,
        word: u64,
    },
    Sample {
        handle: u32,
        coordinates: [Slot; 2],
        /// The register with the layer, for an array.
        layer: Option<Slot>,
        /// By the quad's derivatives, else level 0.
        derivatives: bool,
        /// Per component of the texel.
        to: [Option<Slot>; 4],
    },
    /// `FSETP`, `FSET`.
    Compare {
        /// The outcome, and that of the negated comparison.
        to: [Option<Slot>; 2],
        x: Operand,
        y: Operand,
        flush: bool,
        /// As `alu::compare` takes it.
        comparison: u8,
        with: Condition,
        /// As `alu::boolean` takes it.
        by: u8,
        /// What a true outcome gives.
        one: u32,
    },
    /// `FMNMX`: the lesser where `least` holds.
    Extreme {
        to: Slot,
        x: Operand,
        y: Operand,
        flush: bool,
        least: Condition,
    },
    /// `a` where the condition holds, else `b`: what an instruction leaves
    /// that some lanes do not execute.
    Select {
        to: Slot,
        condition: Condition,
        a: Slot,
        b: Slot,
    },
    /// `KIL` of the lanes for which the condition holds.
    Kill(Condition),
    /// An instruction for the interpreter's code: index into
    /// [`Prepared::others`].
    Other(u16),
}

/// A predicate operand: holds where the value is not 0, or is.
#[derive(Debug, Clone, Copy)]
struct Condition {
    slot: Slot,
    negated: bool,
}

impl Condition {
    #[inline(always)]
    fn load(self, values: &[Value]) -> [bool; 4] {
        values[usize::from(self.slot)].map(|v| (v != 0) != self.negated)
    }

    /// The lanes for which it holds.
    #[inline(always)]
    fn lanes(self, values: &[Value]) -> Mask {
        let holds = self.load(values);
        (0..4).fold(0, |mask, l| mask | Mask::from(holds[l]) << l)
    }
}

/// Architectural state of a lane. Programs that use the condition code are
/// for the interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Register(u8),
    Predicate(u8),
}

/// An instruction with the values it reads and writes.
#[derive(Debug)]
struct Other {
    inst: Inst,
    pc: u32,
    reads: Vec<(Place, Slot)>,
    writes: Vec<(Place, Slot)>,
}

/// Steps up to where the quads of a draw may part.
#[derive(Debug, Default)]
struct Block {
    steps: Vec<Step>,
    end: End,
}

#[derive(Debug, Default)]
enum End {
    /// The program's end, with where its outputs are.
    Finish {
        /// (render target, component, value).
        colors: Vec<(u8, u8, Slot)>,
        depth: Option<Slot>,
    },
    /// On with one of two blocks, if all lanes agree.
    Branch {
        condition: Condition,
        taken: u16,
        other: u16,
    },
    /// Something for the interpreter.
    #[default]
    Interpret,
}

/// A pixel program ready for the quads of one draw.
#[derive(Debug)]
pub struct Prepared {
    /// The first is where the program starts.
    blocks: Vec<Block>,
    others: Vec<Other>,
    constants: Vec<u32>,
    values: usize,
}

/// Values the steps write are numbered from here until the constants are
/// all known.
const WRITTEN: Slot = 1 << 15;

/// Instructions followed, on all ways through a program together, and the
/// blocks they may make: beyond that the interpreter takes over.
const LONGEST: usize = 4096;
const BLOCKS: usize = 64;

static FLAT: [Plane; 256] = [Plane {
    dx: 0.0,
    dy: 0.0,
    base: 0.0,
}; 256];

/// A machine to execute single instructions with that need nothing of a
/// quad but registers.
fn machine<'e, const L: usize>(program: &'e [Option<Inst>], env: &'e Env<'e>) -> Box<Machine<'e, L>>
where
    [Local; L]: Default,
{
    Box::new(Machine {
        code: program,
        env,
        lanes: std::array::from_fn(|_| Lane::new()),
        io: Io::Fragment {
            planes: &FLAT,
            x: 0,
            y: 0,
            covered: [true; 4],
            centroids: [[0.5; 2]; 4],
        },
        op: Op::Invalid,
        word: 0,
        pc: 0,
        steps: 0,
        local: Default::default(),
    })
}

impl<const L: usize> Machine<'_, L> {
    fn put(&mut self, lane: usize, place: Place, value: u32) {
        match place {
            Place::Register(r) => self.set(lane, r.into(), value),
            Place::Predicate(p) => self.set_pred(lane, p.into(), value != 0),
        }
    }

    fn get(&self, lane: usize, place: Place) -> u32 {
        match place {
            Place::Register(r) => self.r(lane, r.into()),
            Place::Predicate(p) => self.pred(lane, p.into()).into(),
        }
    }

    fn execute_alone(&mut self, inst: Inst, pc: u32) -> Result<(), Unmodeled> {
        (self.op, self.word, self.pc) = (inst.op, inst.word, pc);
        self.execute((1 << L) - 1)
    }
}

/// Where the values of a lane are at some point of a program.
#[derive(Clone)]
struct Lanes {
    registers: [Slot; 256],
    predicates: [Slot; 8],
    stack: Vec<(Kind, u32)>,
    pc: u32,
}

/// Follows a program.
struct Builder<'e> {
    program: &'e Program,
    env: &'e Env<'e>,
    /// Computes what depends on constants only.
    machine: Box<Machine<'e, 1>>,
    constants: Vec<u32>,
    written: Slot,
    followed: usize,
    blocks: Vec<Block>,
    others: Vec<Other>,
    at: Lanes,
    /// Of the block being built.
    steps: Vec<Step>,
}

/// What to do after an instruction.
enum Then {
    Next,
    Jump(u32),
    End(End),
}

fn is_constant(slot: Slot) -> bool {
    slot < WRITTEN
}

impl Builder<'_> {
    fn constant(&mut self, value: u32) -> Slot {
        let known = self.constants.iter().position(|&c| c == value);
        known.unwrap_or_else(|| {
            self.constants.push(value);
            self.constants.len() - 1
        }) as Slot
    }

    fn value(&self, slot: Slot) -> Option<u32> {
        self.constants.get(usize::from(slot)).copied()
    }

    fn fresh(&mut self) -> Slot {
        self.written += 1;
        WRITTEN + self.written - 1
    }

    fn slot(&mut self, place: Place) -> Slot {
        match place {
            Place::Register(r) if u32::from(r) >= RZ => self.constant(0),
            Place::Register(r) => self.at.registers[usize::from(r)],
            Place::Predicate(p) => self.at.predicates[usize::from(p)],
        }
    }

    /// From now on the value of `place` is `slot`, for the lanes for which
    /// `guard` holds if there is one.
    fn assign(&mut self, place: Place, slot: Slot, guard: Option<Condition>) {
        let slot = match guard {
            None => slot,
            Some(condition) => {
                let (to, b) = (self.fresh(), self.slot(place));
                self.steps.push(Step::Select {
                    to,
                    condition,
                    a: slot,
                    b,
                });
                to
            }
        };
        match place {
            Place::Register(r) if u32::from(r) >= RZ => {}
            Place::Register(r) => self.at.registers[usize::from(r)] = slot,
            Place::Predicate(p) if u32::from(p) == PT => {}
            Place::Predicate(p) => self.at.predicates[usize::from(p)] = slot,
        }
    }

    /// A register as an operand.
    fn read(&mut self, register: u32) -> Slot {
        // Vector operands may run past R254; RZ and beyond read 0.
        self.slot(Place::Register(register.min(RZ) as u8))
    }

    /// The predicate operand at bit `low` of `w` (see
    /// [`Machine::src_pred`]).
    fn condition(&mut self, w: u64, low: u32) -> Condition {
        Condition {
            slot: self.slot(Place::Predicate(bits(w, low, 3) as u8)),
            negated: bit(w, low + 3),
        }
    }

    /// Whether a condition holds for all lanes of all quads or for none,
    /// if it does not depend on them.
    fn settled(&self, condition: Condition) -> Option<bool> {
        let value = self.value(condition.slot)?;
        Some((value != 0) != condition.negated)
    }

    /// Builds the block that starts at `self.at`, and those after it.
    fn block(&mut self) -> u16 {
        let index = self.blocks.len();
        self.blocks.push(Block::default());
        let steps = std::mem::take(&mut self.steps);
        let end = loop {
            let pc = self.at.pc;
            let inst = self.program.code.get((pc / 8) as usize).copied().flatten();
            self.followed += 1;
            let Some(inst) = inst.filter(|_| self.followed <= LONGEST) else {
                break End::Interpret;
            };
            match self.instruction(inst).unwrap_or(Then::End(End::Interpret)) {
                Then::Next => self.at.pc = next_pc(pc),
                Then::Jump(target) => self.at.pc = target,
                Then::End(end) => break end,
            }
        };
        self.blocks[index] = Block {
            steps: std::mem::replace(&mut self.steps, steps),
            end,
        };
        index as u16
    }

    /// Where the outputs are, as `run_fragment` finds them.
    fn finish(&mut self) -> End {
        let header = &self.program.header;
        let mut colors = Vec::new();
        let mut base = 0;
        for target in 0..8 {
            let mask = header.ps_color_mask(target);
            if mask == 0 {
                continue;
            }
            for component in 0..4 {
                if mask & (1 << component) != 0 {
                    let slot = self.at.registers[(base + component) as usize];
                    colors.push((target as u8, component as u8, slot));
                }
            }
            base += 4;
        }
        let depth = header
            .ps_writes_depth()
            .then(|| self.at.registers[(base + 1) as usize]);
        End::Finish { colors, depth }
    }

    /// Follows one instruction; `None` if it is one for the interpreter.
    fn instruction(&mut self, inst: Inst) -> Option<Then> {
        let (w, pc) = (inst.word, self.at.pc);
        if let Op::Ssy | Op::Pbk | Op::Pcnt = inst.op {
            // Without a guard, see `Machine::step`.
            let kind = match inst.op {
                Op::Ssy => Kind::Sync,
                Op::Pbk => Kind::Break,
                _ => Kind::Continue,
            };
            if bit(w, 5) || self.at.stack.len() == STACK_DEPTH {
                return None;
            }
            self.at.stack.push((kind, branch_target(w, pc)?));
            return Some(Then::Next);
        }
        let guard = self.condition(w, 16);
        let guard = match self.settled(guard) {
            Some(false) => return Some(Then::Next),
            Some(true) => None,
            None => Some(guard),
        };
        // Whether the condition code test at bit 0 is T.
        let always = bits(w, 0, 5) == 15;
        match inst.op {
            Op::Nop | Op::Depbar | Op::Membar => Some(Then::Next),
            // What some lanes do and others do not splits the program where
            // it stands: each block comes back here with the guard settled.
            Op::Bra | Op::Sync | Op::Brk | Op::Cont | Op::Exit | Op::Texs | Op::Ldc
                if guard.is_some() =>
            {
                self.split(guard?, w)
            }
            Op::Bra => {
                if !always || bits(w, 5, 2) != 0 || is_branch_to_self(w, pc) {
                    return None;
                }
                Some(Then::Jump(branch_target(w, pc)?))
            }
            Op::Brx => {
                let offset = self.read(bits(w, 8, 8));
                let offset = self.value(offset)? as i32;
                if !always || bits(w, 5, 2) != 0 || guard.is_some() {
                    return None;
                }
                let base = i64::from(pc) + 8 + i64::from(sext(bits(w, 20, 24), 24));
                let target = u32::try_from(base + i64::from(offset)).ok()?;
                let target = if target % 32 == 0 { target + 8 } else { target };
                target.is_multiple_of(8).then_some(Then::Jump(target))
            }
            Op::Sync | Op::Brk | Op::Cont => {
                let kind = match inst.op {
                    Op::Sync => Kind::Sync,
                    Op::Brk => Kind::Break,
                    _ => Kind::Continue,
                };
                if !always {
                    return None;
                }
                loop {
                    let (entry, target) = self.at.stack.pop()?;
                    if entry == kind {
                        return Some(Then::Jump(target));
                    }
                    if kind == Kind::Sync || entry != Kind::Sync {
                        return None;
                    }
                }
            }
            Op::Exit => (always && !bit(w, 5)).then(|| Then::End(self.finish())),
            Op::Kil => {
                if !always {
                    return None;
                }
                let condition = guard.unwrap_or(Condition {
                    slot: self.constant(1),
                    negated: false,
                });
                self.steps.push(Step::Kill(condition));
                Some(Then::Next)
            }
            _ => {
                self.compute(inst, guard)?;
                Some(Then::Next)
            }
        }
    }

    /// Goes on in two blocks from the instruction at hand, `w`: one in which
    /// its guard holds and one in which it does not. In each the guard's
    /// predicate is a constant from there on, as all lanes agree.
    fn split(&mut self, guard: Condition, w: u64) -> Option<Then> {
        if self.blocks.len() + 2 > BLOCKS {
            return None;
        }
        let predicate = Place::Predicate(bits(w, 16, 3) as u8);
        let at = self.at.clone();
        let mut side = |holds: bool| {
            self.at = at.clone();
            let value = self.constant(u32::from(holds != guard.negated));
            self.assign(predicate, value, None);
            self.block()
        };
        let (taken, other) = (side(true), side(false));
        Some(Then::End(End::Branch {
            condition: guard,
            taken,
            other,
        }))
    }
}

impl Prepared {
    /// `program` for the draw whose pixel stage has `env`; `None` if it is
    /// one for the interpreter.
    pub fn new<'e>(program: &'e Program, env: &'e Env<'e>) -> Option<Prepared> {
        let prepared = Self::build(program, env);
        DRAWS[usize::from(prepared.is_none())].fetch_add(1, Ordering::Relaxed);
        prepared
    }

    fn build<'e>(program: &'e Program, env: &'e Env<'e>) -> Option<Prepared> {
        let header = &program.header;
        if header.shader_type() != ShaderType::Pixel || header.ps_writes_sample_mask() {
            return None;
        }
        let mut b = Builder {
            program,
            env,
            machine: machine(&program.code, env),
            // Registers and predicates start at zero; PT holds.
            constants: vec![0, 1],
            written: 0,
            followed: 0,
            blocks: Vec::new(),
            others: Vec::new(),
            at: Lanes {
                registers: [0; 256],
                predicates: [0, 0, 0, 0, 0, 0, 0, 1],
                stack: Vec::new(),
                pc: 8,
            },
            steps: Vec::new(),
        };
        b.block();
        if matches!(b.blocks[0].end, End::Interpret) {
            return None;
        }
        let mut prepared = Prepared {
            blocks: b.blocks,
            others: b.others,
            constants: b.constants,
            values: 0,
        };
        prepared.trim(b.written);
        prepared.number(b.written);
        Some(prepared)
    }

    /// Drops the steps whose values nothing reads.
    fn trim(&mut self, written: Slot) {
        let mut read = vec![false; usize::from(WRITTEN) + usize::from(written)];
        // A block comes before those after it.
        for block in self.blocks.iter_mut().rev() {
            match &mut block.end {
                End::Finish { colors, depth } => {
                    colors.iter().for_each(|c| read[usize::from(c.2)] = true);
                    depth.iter().for_each(|&d| read[usize::from(d)] = true);
                }
                End::Branch { condition, .. } => read[usize::from(condition.slot)] = true,
                End::Interpret => {}
            }
            let mut kept = std::mem::take(&mut block.steps);
            kept.reverse();
            kept.retain_mut(|step| {
                // A sample, and an input read as a constant, may be refused.
                let mut needed = matches!(
                    step,
                    Step::Kill(_) | Step::Sample { .. } | Step::Interpolate { constant: true, .. }
                );
                visit(step, &mut self.others, |slot, writes| {
                    needed |= writes && read[usize::from(*slot)];
                });
                if needed {
                    visit(step, &mut self.others, |slot, writes| {
                        read[usize::from(*slot)] |= !writes;
                    });
                }
                needed
            });
            kept.reverse();
            block.steps = kept;
        }
    }

    /// Numbers the values: the constants, then what the steps write, where
    /// two blocks of which a quad takes one use the same room.
    fn number(&mut self, written: Slot) {
        const NONE: Slot = Slot::MAX;
        let mut constants = Vec::new();
        let mut places = vec![NONE; usize::from(WRITTEN) + usize::from(written)];
        // The constants that are read.
        for block in &mut self.blocks {
            let mut constant = |slot: Slot| {
                if is_constant(slot) && places[usize::from(slot)] == NONE {
                    places[usize::from(slot)] = constants.len() as Slot;
                    constants.push(self.constants[usize::from(slot)]);
                }
            };
            for step in &mut block.steps {
                visit(step, &mut self.others, |slot, _| constant(*slot));
            }
            visit_end(&mut block.end, |slot| constant(*slot));
        }
        self.constants = constants;
        self.values = self.constants.len();
        let mut starts = vec![self.values; self.blocks.len()];
        for index in 0..self.blocks.len() {
            let block = &mut self.blocks[index];
            let mut next = starts[index];
            for step in &mut block.steps {
                visit(step, &mut self.others, |slot, writes| {
                    if writes {
                        places[usize::from(*slot)] = next as Slot;
                        next += 1;
                    }
                });
                visit(step, &mut self.others, |slot, _| {
                    *slot = places[usize::from(*slot)];
                });
            }
            visit_end(&mut block.end, |slot| *slot = places[usize::from(*slot)]);
            if let End::Branch { taken, other, .. } = block.end {
                starts[usize::from(taken)] = next;
                starts[usize::from(other)] = next;
            }
            self.values = self.values.max(next);
        }
    }

    /// Room for the values of one thread's quads.
    pub(crate) fn values<'e>(&self, program: &'e Program, env: &'e Env<'e>) -> Values<'e> {
        let mut values = vec![[0; 4]; self.values];
        for (value, &constant) in values.iter_mut().zip(&self.constants) {
            *value = [constant; 4];
        }
        Values {
            values,
            machine: (!self.others.is_empty()).then(|| machine(&program.code, env)),
        }
    }

    #[inline(always)]
    pub(crate) fn run(
        &self,
        Values { values, machine }: &mut Values<'_>,
        env: &Env<'_>,
        quad: &mut Quad<'_>,
    ) -> Result<bool, Unmodeled> {
        let float = |values: &[Value], slot: Slot, lane: usize| {
            f32::from_bits(values[usize::from(slot)][lane])
        };
        // The lanes that executed `KIL`.
        let mut killed: Mask = 0;
        let mut block = &self.blocks[0];
        loop {
            for step in &block.steps {
                match *step {
                    Step::Interpolate {
                        to,
                        attribute,
                        by,
                        constant,
                        centroid,
                        saturate,
                    } => {
                        let plane = quad.planes[usize::from(attribute)];
                        if constant && !(plane.dx == 0.0 && plane.dy == 0.0) {
                            // The interpreter says why not.
                            return Ok(false);
                        }
                        let offsets = if centroid {
                            quad.centroids
                        } else {
                            [[0.5; 2]; 4]
                        };
                        let (left, right) = (quad.x as f32, (quad.x + 1) as f32);
                        let (top, bottom) = (quad.y as f32, (quad.y + 1) as f32);
                        let (xs, ys) = ([left, right, left, right], [top, top, bottom, bottom]);
                        let factor = by.map(|by| values[usize::from(by)].map(f32::from_bits));
                        let mut value: [f32; 4] = if constant {
                            [plane.base; 4]
                        } else {
                            std::array::from_fn(|l| {
                                let [px, py] = [xs[l] + offsets[l][0], ys[l] + offsets[l][1]];
                                plane.base + plane.dx * px + plane.dy * py
                            })
                        };
                        if let Some(factor) = factor {
                            value = std::array::from_fn(|l| value[l] * factor[l]);
                        }
                        if any_nan(&value) {
                            value = std::array::from_fn(|l| {
                                let [px, py] = [xs[l] + offsets[l][0], ys[l] + offsets[l][1]];
                                alu::interpolate(&plane, constant, px, py, factor.map(|f| f[l]))
                            });
                        }
                        if saturate {
                            value = value.map(alu::saturate);
                        }
                        values[usize::from(to)] = value.map(f32::to_bits);
                    }
                    Step::Add {
                        to,
                        x,
                        y,
                        flush,
                        saturate,
                        form,
                        a,
                        b,
                    } => {
                        let (x, y) = (x.load(values, flush), y.load(values, flush));
                        let mut v = flushed(std::array::from_fn(|l| x[l] + y[l]), flush);
                        if any_nan(&v) {
                            v = std::array::from_fn(|l| {
                                alu::fadd(
                                    form.word,
                                    form.wide,
                                    float(values, a, l),
                                    float(values, b, l),
                                )
                            });
                        }
                        finish(values, to, v, saturate);
                    }
                    Step::Multiply {
                        how,
                        to,
                        x,
                        y,
                        flush,
                        saturate,
                        form,
                        a,
                        b,
                    } => {
                        let (x, y) = (x.load(values, flush), y.load(values, flush));
                        let v = if how == Arithmetic::TowardZero {
                            std::array::from_fn(|l| toward_zero(f64::from(x[l]) * f64::from(y[l])))
                        } else {
                            std::array::from_fn(|l| x[l] * y[l])
                        };
                        let mut v = flushed(v, flush);
                        if how == Arithmetic::Scalar || any_nan(&v) {
                            v = std::array::from_fn(|l| {
                                alu::fmul(
                                    form.word,
                                    form.wide,
                                    float(values, a, l),
                                    float(values, b, l),
                                )
                            });
                        }
                        finish(values, to, v, saturate);
                    }
                    Step::MultiplyAdd {
                        how,
                        to,
                        x,
                        y,
                        z,
                        flush,
                        saturate,
                        form,
                        a,
                        b,
                        c,
                    } => {
                        let x = x.load(values, flush);
                        let y = y.load(values, flush);
                        let z = z.load(values, flush);
                        let mut v =
                            flushed(std::array::from_fn(|l| x[l].mul_add(y[l], z[l])), flush);
                        if how == Arithmetic::Scalar || any_nan(&v) {
                            v = std::array::from_fn(|l| {
                                alu::ffma(
                                    form.word,
                                    form.wide,
                                    float(values, a, l),
                                    float(values, b, l),
                                    float(values, c, l),
                                )
                            });
                        }
                        finish(values, to, v, saturate);
                    }
                    Step::Function {
                        to,
                        x,
                        saturate,
                        word,
                    } => {
                        let v = std::array::from_fn(|l| {
                            alu::mufu(word, float(values, x, l)).expect("checked by `instruction`")
                        });
                        finish(values, to, v, saturate);
                    }
                    Step::Sample {
                        handle,
                        coordinates: [s, t],
                        layer,
                        derivatives,
                        to,
                    } => {
                        // Lanes that are gone sample nothing, and leave the
                        // others their coordinates as they were.
                        if killed != 0 {
                            return Ok(false);
                        }
                        let coordinates: [[f32; 3]; 4] = std::array::from_fn(|l| {
                            [float(values, s, l), float(values, t, l), 0.0]
                        });
                        let layers = layer
                            .map(|layer| values[usize::from(layer)].map(|layer| layer & 0xFFFF));
                        let lod = if derivatives {
                            Lod::Derivatives {
                                ddx: std::array::from_fn(|i| coordinates[1][i] - coordinates[0][i]),
                                ddy: std::array::from_fn(|i| coordinates[2][i] - coordinates[0][i]),
                                bias: 0.0,
                            }
                        } else {
                            Lod::Level(0.0)
                        };
                        let texels = env
                            .textures
                            .sample_quad(handle, &coordinates, layers, lod)?;
                        for (component, to) in to.iter().enumerate() {
                            if let Some(to) = to {
                                values[usize::from(*to)] =
                                    std::array::from_fn(|l| texels[l][component].to_bits());
                            }
                        }
                    }
                    Step::Compare {
                        to,
                        x,
                        y,
                        flush,
                        comparison,
                        with,
                        by,
                        one,
                    } => {
                        let (x, y) = (x.load(values, flush), y.load(values, flush));
                        let with = with.load(values);
                        let holds: [bool; 4] =
                            std::array::from_fn(|l| alu::compare(x[l], y[l], comparison.into()));
                        for (to, negated) in to.into_iter().zip([false, true]) {
                            if let Some(to) = to {
                                values[usize::from(to)] =
                                    std::array::from_fn(|l| {
                                        match alu::boolean(holds[l] != negated, with[l], by.into())
                                        {
                                            true => one,
                                            false => 0,
                                        }
                                    });
                            }
                        }
                    }
                    Step::Extreme {
                        to,
                        x,
                        y,
                        flush,
                        least,
                    } => {
                        let (x, y) = (x.load(values, flush), y.load(values, flush));
                        let least = least.load(values);
                        values[usize::from(to)] = std::array::from_fn(|l| {
                            match least[l] {
                                true => crate::maxwell::float::min(x[l], y[l]),
                                false => crate::maxwell::float::max(x[l], y[l]),
                            }
                            .to_bits()
                        });
                    }
                    Step::Select {
                        to,
                        condition,
                        a,
                        b,
                    } => {
                        let holds = condition.load(values);
                        let (a, b) = (values[usize::from(a)], values[usize::from(b)]);
                        values[usize::from(to)] =
                            std::array::from_fn(|l| if holds[l] { a[l] } else { b[l] });
                    }
                    Step::Kill(condition) => {
                        killed |= condition.lanes(values);
                        if killed == 0xF {
                            discard(quad, killed);
                            return Ok(true);
                        }
                    }
                    Step::Other(index) => {
                        let other = &self.others[usize::from(index)];
                        let machine = machine.as_mut().expect("made for programs with others");
                        for &(place, slot) in &other.reads {
                            for (lane, &value) in values[usize::from(slot)].iter().enumerate() {
                                machine.put(lane, place, value);
                            }
                        }
                        if machine.execute_alone(other.inst, other.pc).is_err() {
                            // The interpreter says why.
                            return Ok(false);
                        }
                        for &(place, slot) in &other.writes {
                            values[usize::from(slot)] =
                                std::array::from_fn(|lane| machine.get(lane, place));
                        }
                    }
                }
            }
            match &block.end {
                End::Finish { colors, depth } => {
                    for (lane, out) in quad.outputs.iter_mut().enumerate() {
                        *out = FragmentOutput::default();
                        if !quad.covered[lane] || killed & (1 << lane) != 0 {
                            continue;
                        }
                        for &(target, component, slot) in colors {
                            out.colors[usize::from(target)][usize::from(component)] =
                                float(values, slot, lane);
                        }
                        out.depth = depth.map(|slot| float(values, slot, lane));
                    }
                    if killed != 0 {
                        discard(quad, killed);
                    }
                    return Ok(true);
                }
                End::Branch {
                    condition,
                    taken,
                    other,
                } => {
                    let running = 0xF & !killed;
                    let holds = condition.lanes(values) & running;
                    let next = if holds == running {
                        taken
                    } else if holds == 0 {
                        other
                    } else {
                        return Ok(false);
                    };
                    block = &self.blocks[usize::from(*next)];
                }
                End::Interpret => return Ok(false),
            }
        }
    }
}

/// The outputs of the lanes in `killed`: none.
fn discard(quad: &mut Quad<'_>, killed: Mask) {
    for (lane, out) in quad.outputs.iter_mut().enumerate() {
        if killed & (1 << lane) != 0 {
            *out = FragmentOutput {
                discarded: quad.covered[lane],
                ..Default::default()
            };
        }
    }
}

/// Calls `f` for every value a step reads (`false`) and writes (`true`).
fn visit(step: &mut Step, others: &mut [Other], mut f: impl FnMut(&mut Slot, bool)) {
    match step {
        Step::Interpolate { to, by, .. } => {
            by.iter_mut().for_each(|slot| f(slot, false));
            f(to, true);
        }
        Step::Add { to, x, y, a, b, .. } | Step::Multiply { to, x, y, a, b, .. } => {
            for slot in [&mut x.slot, &mut y.slot, a, b] {
                f(slot, false);
            }
            f(to, true);
        }
        Step::MultiplyAdd {
            to,
            x,
            y,
            z,
            a,
            b,
            c,
            ..
        } => {
            for slot in [&mut x.slot, &mut y.slot, &mut z.slot, a, b, c] {
                f(slot, false);
            }
            f(to, true);
        }
        Step::Function { to, x, .. } => {
            f(x, false);
            f(to, true);
        }
        Step::Sample {
            coordinates,
            layer,
            to,
            ..
        } => {
            coordinates.iter_mut().for_each(|slot| f(slot, false));
            layer.iter_mut().for_each(|slot| f(slot, false));
            to.iter_mut().flatten().for_each(|slot| f(slot, true));
        }
        Step::Compare { to, x, y, with, .. } => {
            for slot in [&mut x.slot, &mut y.slot, &mut with.slot] {
                f(slot, false);
            }
            to.iter_mut().flatten().for_each(|slot| f(slot, true));
        }
        Step::Extreme {
            to, x, y, least, ..
        } => {
            for slot in [&mut x.slot, &mut y.slot, &mut least.slot] {
                f(slot, false);
            }
            f(to, true);
        }
        Step::Select {
            to,
            condition,
            a,
            b,
        } => {
            for slot in [&mut condition.slot, a, b] {
                f(slot, false);
            }
            f(to, true);
        }
        Step::Kill(condition) => f(&mut condition.slot, false),
        Step::Other(index) => {
            let other = &mut others[usize::from(*index)];
            other.reads.iter_mut().for_each(|(_, slot)| f(slot, false));
            other.writes.iter_mut().for_each(|(_, slot)| f(slot, true));
        }
    }
}

fn visit_end(end: &mut End, mut f: impl FnMut(&mut Slot)) {
    match end {
        End::Finish { colors, depth } => {
            colors.iter_mut().for_each(|(_, _, slot)| f(slot));
            depth.iter_mut().for_each(f);
        }
        End::Branch { condition, .. } => f(&mut condition.slot),
        End::Interpret => {}
    }
}

#[inline(always)]
fn any_nan(v: &[f32; 4]) -> bool {
    v[0].is_nan() | v[1].is_nan() | v[2].is_nan() | v[3].is_nan()
}

/// `alu::round_f64` toward zero: the nearest value, or the next one of
/// lesser magnitude if that is further from zero than `v`.
#[inline(always)]
fn toward_zero(v: f64) -> f32 {
    let nearest = v as f32;
    let beyond = f64::from(nearest).abs() > v.abs();
    f32::from_bits(nearest.to_bits() - u32::from(beyond))
}

/// [`alu::flush`] of all lanes.
#[inline(always)]
fn flushed(v: [f32; 4], enabled: bool) -> [f32; 4] {
    if !enabled {
        return v;
    }
    std::array::from_fn(|l| {
        let bits = v[l].to_bits();
        let kept = if bits & 0x7F80_0000 == 0 {
            0x8000_0000
        } else {
            u32::MAX
        };
        f32::from_bits(bits & kept)
    })
}

#[inline(always)]
fn finish(values: &mut [Value], to: Slot, v: [f32; 4], saturate: bool) {
    let v = if saturate { v.map(alu::saturate) } else { v };
    values[usize::from(to)] = v.map(f32::to_bits);
}

impl Operand {
    fn new(slot: Slot, absolute: bool, negated: bool) -> Operand {
        Operand {
            slot,
            and: if absolute { 0x7FFF_FFFF } else { u32::MAX },
            xor: u32::from(negated) << 31,
        }
    }

    #[inline(always)]
    fn load(self, values: &[Value], flush: bool) -> [f32; 4] {
        let value = values[usize::from(self.slot)];
        flushed(
            std::array::from_fn(|l| f32::from_bits((value[l] & self.and) ^ self.xor)),
            flush,
        )
    }
}

/// What a prepared program needs to know of an instruction to have it
/// executed by the interpreter's code.
struct Effects {
    reads: Vec<Place>,
    writes: Vec<Place>,
}

/// The [`Effects`] of the instructions whose fields are listed here.
fn effects(inst: Inst) -> Option<Effects> {
    use Op::*;
    let w = inst.word;
    let register = |low: u32| Place::Register(bits(w, low, 8) as u8);
    let predicate = |low: u32| Place::Predicate(bits(w, low, 3) as u8);
    // Which registers are operands: A at 8, B at 20, C at 39; whether the
    // predicate at 39 is one.
    let (a, b, c, p) = match inst.op {
        FaddR | FmulR | IaddR | LopR | ShlR | ShrR | IscaddR => (true, true, false, false),
        FaddI | FaddC | Fadd32i | FmulI | FmulC | Fmul32i | IaddI | IaddC | Iadd32i | LopI
        | LopC | Lop32i | ShlI | ShlC | ShrI | ShrC | IscaddI | IscaddC | Iscadd32i | Mufu => {
            (true, false, false, false)
        }
        FfmaR | BfiR | IcmpR | Iadd3R | Lop3R | XmadR | ShfLR | ShfRR => (true, true, true, false),
        FfmaI | FfmaC | FfmaRc | BfiI | BfiC | BfiRc | IcmpI | IcmpC | IcmpRc | Iadd3I | Iadd3C
        | Lop3I | Lop3C | XmadI | XmadC | XmadRc | ShfLI | ShfRI => (true, false, true, false),
        FmnmxR | SelR | FsetR | FsetpR | IsetR | IsetpR | ImnmxR => (true, true, false, true),
        FmnmxI | FmnmxC | SelI | SelC | FsetI | FsetC | FsetpI | FsetpC | IsetI | IsetC
        | IsetpI | IsetpC | ImnmxI | ImnmxC => (true, false, false, true),
        BfeR | ImulR => (true, true, false, false),
        BfeI | BfeC | ImulI | ImulC => (true, false, false, false),
        MovR | F2iR | I2fR | I2iR | RroR => (false, true, false, false),
        MovI | MovC | Mov32i | F2iI | F2iC | I2fI | I2fC | I2iI | I2iC | RroI | RroC => {
            (false, false, false, false)
        }
        // Between 32-bit floats; others are pairs of registers.
        F2fR if bits(w, 8, 4) == 0b1010 => (false, true, false, false),
        F2fI | F2fC if bits(w, 8, 4) == 0b1010 => (false, false, false, false),
        _ => return None,
    };
    let mut reads = Vec::new();
    for (operand, low) in [(a, 8), (b, 20), (c, 39)] {
        if operand {
            reads.push(register(low));
        }
    }
    if p {
        reads.push(predicate(39));
    }
    let writes = match inst.op {
        FsetpR | FsetpI | FsetpC | IsetpR | IsetpI | IsetpC => vec![predicate(3), predicate(0)],
        LopR | LopI | LopC | Lop3R => vec![register(0), predicate(48)],
        _ => vec![register(0)],
    };
    Some(Effects { reads, writes })
}

/// Whether an instruction reads or writes the condition code, or might.
fn uses_flags(inst: Inst) -> bool {
    use Op::*;
    let w = inst.word;
    match inst.op {
        // Bit 47 is FTZ.
        FsetpR | FsetpI | FsetpC => false,
        // CC, and X.
        Fadd32i | Fmul32i | Ffma32i | Iadd32i | Iscadd32i | Lop32i => {
            bit(w, 52) || bit(w, 53) && inst.op == Iadd32i
        }
        Mov32i => false,
        IaddR | IaddI | IaddC | IsetR | IsetI | IsetC | IsetpR | IsetpI | IsetpC => {
            bit(w, 47) || bit(w, 43)
        }
        Iadd3R | Iadd3I | Iadd3C => bit(w, 47) || bit(w, 48),
        _ => bit(w, 47),
    }
}

impl Builder<'_> {
    /// Adds what an instruction computes, for the lanes for which `guard`
    /// holds.
    fn compute(&mut self, inst: Inst, guard: Option<Condition>) -> Option<()> {
        if inst.op == Op::Ldc {
            return self.load_constant(inst);
        }
        if let Some(Effects { reads, writes }) = effects(inst)
            && !uses_flags(inst)
        {
            let slots: Vec<Slot> = reads.iter().map(|&place| self.slot(place)).collect();
            if slots.iter().all(|&slot| is_constant(slot)) {
                for (&place, &slot) in reads.iter().zip(&slots) {
                    self.machine
                        .put(0, place, self.constants[usize::from(slot)]);
                }
                self.machine.execute_alone(inst, self.at.pc).ok()?;
                for place in writes {
                    let value = self.machine.get(0, place);
                    let slot = self.constant(value);
                    self.assign(place, slot, guard);
                }
                return Some(());
            }
            if self.together(inst, guard).is_none() {
                let writes: Vec<_> = writes.iter().map(|&place| (place, self.fresh())).collect();
                self.steps.push(Step::Other(self.others.len() as u16));
                self.others.push(Other {
                    inst,
                    pc: self.at.pc,
                    reads: reads.into_iter().zip(slots).collect(),
                    writes: writes.clone(),
                });
                for (place, slot) in writes {
                    self.assign(place, slot, guard);
                }
            }
            return Some(());
        }
        self.together(inst, guard)
    }

    /// `LDC` from an address the draw's constants settle.
    fn load_constant(&mut self, inst: Inst) -> Option<()> {
        let w = inst.word;
        let (rd, ra) = (bits(w, 0, 8), bits(w, 8, 8));
        let address = self.read(ra);
        let address = self.value(address)?;
        self.machine.put(0, Place::Register(ra as u8), address);
        self.machine.execute_alone(inst, self.at.pc).ok()?;
        // B64 loads a pair.
        let count = if bits(w, 48, 3) == 5 { 2 } else { 1 };
        for register in (rd..rd + count).filter(|&r| r < RZ) {
            let place = Place::Register(register as u8);
            let value = self.machine.get(0, place);
            let slot = self.constant(value);
            self.assign(place, slot, None);
        }
        Some(())
    }

    /// A constant buffer word, if it is one the interpreter reads.
    fn buffer(&mut self, slot: u32, offset: u32) -> Option<u32> {
        let buffer = self.env.const_buffers.get(slot as usize)?;
        let (start, end) = (offset as usize, offset as usize + 4);
        match buffer.data.get(start..end) {
            Some(data) => Some(u32::from_le_bytes(data.try_into().expect("4 bytes"))),
            None => (end > buffer.size).then_some(0),
        }
    }

    fn buffer_operand(&mut self, w: u64) -> Option<Slot> {
        let value = self.buffer(bits(w, 34, 5), bits(w, 20, 14) * 4)?;
        Some(self.constant(value))
    }

    /// Operand B, as [`Machine::b`].
    fn b(&mut self, w: u64, form: Form) -> Option<Slot> {
        Some(match form {
            Form::R => self.read(bits(w, 20, 8)),
            Form::I => self.constant(imm20(w) as u32),
            Form::F => self.constant((imm20(w) as u32) << 12),
            Form::C => self.buffer_operand(w)?,
            Form::Rc => self.read(bits(w, 39, 8)),
            Form::Imm32 => self.constant((w >> 20) as u32),
        })
    }

    /// Adds an instruction as a step that computes the lanes together;
    /// `None` if there is none for it.
    fn together(&mut self, inst: Inst, guard: Option<Condition>) -> Option<()> {
        let w = inst.word;
        let (rd, ra) = (bits(w, 0, 8), bits(w, 8, 8));
        let form = match inst.op {
            Op::MovR | Op::FaddR | Op::FmulR | Op::FfmaR => Form::R,
            Op::MovI => Form::I,
            Op::FaddI | Op::FmulI | Op::FfmaI => Form::F,
            Op::MovC | Op::FaddC | Op::FmulC | Op::FfmaC => Form::C,
            Op::FfmaRc => Form::Rc,
            Op::Mov32i | Op::Fadd32i | Op::Fmul32i | Op::Ffma32i => Form::Imm32,
            Op::Mufu | Op::Ipa | Op::Texs => Form::R,
            Op::FsetR | Op::FsetpR | Op::FmnmxR => Form::R,
            Op::FsetI | Op::FsetpI | Op::FmnmxI => Form::F,
            Op::FsetC | Op::FsetpC | Op::FmnmxC => Form::C,
            _ => return None,
        };
        let wide = form == Form::Imm32;
        let form32 = Form32 { word: w, wide };
        match inst.op {
            Op::MovR | Op::MovI | Op::MovC | Op::Mov32i => {
                if bits(w, if wide { 12 } else { 39 }, 4) != 15 {
                    return None;
                }
                let from = self.b(w, form)?;
                self.assign(Place::Register(rd as u8), from, guard);
            }
            Op::FaddR | Op::FaddI | Op::FaddC | Op::Fadd32i => {
                if bit(w, if wide { 52 } else { 47 }) || (!wide && bits(w, 39, 2) != 0) {
                    return None;
                }
                let (a, b) = (self.read(ra), self.b(w, form)?);
                let at = |narrow, broad| bit(w, if wide { broad } else { narrow });
                self.add(
                    |to| Step::Add {
                        to,
                        x: Operand::new(a, at(46, 54), at(48, 56)),
                        y: Operand::new(b, at(49, 57), at(45, 53)),
                        flush: at(44, 55),
                        saturate: !wide && bit(w, 50),
                        form: form32,
                        a,
                        b,
                    },
                    rd,
                    guard,
                );
            }
            Op::FmulR | Op::FmulI | Op::FmulC | Op::Fmul32i => {
                let mode = bits(w, if wide { 53 } else { 44 }, 2);
                let (round, scale) = match wide {
                    true => (0, 0),
                    false => (bits(w, 39, 2), bits(w, 41, 3)),
                };
                if bit(w, if wide { 52 } else { 47 }) || mode > 2 || scale > 6 {
                    return None;
                }
                let how = match (mode, scale, round) {
                    (0 | 1, 0, 0) => Arithmetic::Nearest,
                    (0 | 1, 0, 3) => Arithmetic::TowardZero,
                    _ => Arithmetic::Scalar,
                };
                let (a, b) = (self.read(ra), self.b(w, form)?);
                self.add(
                    |to| Step::Multiply {
                        how,
                        to,
                        x: Operand::new(a, false, !wide && bit(w, 48)),
                        y: Operand::new(b, false, false),
                        flush: mode == 1,
                        saturate: bit(w, if wide { 55 } else { 50 }),
                        form: form32,
                        a,
                        b,
                    },
                    rd,
                    guard,
                );
            }
            Op::FfmaR | Op::FfmaI | Op::FfmaC | Op::FfmaRc | Op::Ffma32i => {
                let mode = bits(w, 53, 2);
                if bit(w, if wide { 52 } else { 47 }) || mode > 2 || (!wide && bits(w, 51, 2) != 0)
                {
                    return None;
                }
                let (a, b) = (self.read(ra), self.b(w, form)?);
                let c = match form {
                    Form::Imm32 => self.read(rd),
                    Form::Rc => self.buffer_operand(w)?,
                    _ => self.read(bits(w, 39, 8)),
                };
                let at = |narrow, broad| bit(w, if wide { broad } else { narrow });
                self.add(
                    |to| Step::MultiplyAdd {
                        how: match mode {
                            2 => Arithmetic::Scalar,
                            _ => Arithmetic::Nearest,
                        },
                        to,
                        x: Operand::new(a, false, at(48, 56)),
                        y: Operand::new(b, false, false),
                        z: Operand::new(c, false, at(49, 57)),
                        flush: mode == 1,
                        saturate: at(50, 55),
                        form: form32,
                        a,
                        b,
                        c,
                    },
                    rd,
                    guard,
                );
            }
            Op::Mufu => {
                alu::mufu(w, 1.0)?;
                let x = self.read(ra);
                self.add(
                    |to| Step::Function {
                        to,
                        x,
                        saturate: bit(w, 50),
                        word: w,
                    },
                    rd,
                    guard,
                );
            }
            Op::Ipa => {
                let mode = bits(w, 54, 2);
                let attribute = bits(w, 28, 10);
                if mode > 2
                    || bit(w, 38)
                    || bits(w, 52, 2) > 1
                    || bits(w, 47, 4) != PT
                    || bits(w, 39, 8) != RZ
                    || !attribute.is_multiple_of(4)
                    || attribute == 0x3fc
                {
                    return None;
                }
                let by = (mode == 1).then(|| self.read(bits(w, 20, 8)));
                self.add(
                    |to| Step::Interpolate {
                        to,
                        attribute: (attribute / 4) as u8,
                        by,
                        constant: mode == 2,
                        centroid: bits(w, 52, 2) == 1,
                        saturate: bit(w, 51),
                    },
                    rd,
                    guard,
                );
            }
            Op::Texs => self.texs(w)?,
            Op::FsetR | Op::FsetI | Op::FsetC | Op::FsetpR | Op::FsetpI | Op::FsetpC => {
                let predicates = matches!(inst.op, Op::FsetpR | Op::FsetpI | Op::FsetpC);
                let at = |of_set, of_setp| bit(w, if predicates { of_setp } else { of_set });
                let by = bits(w, 45, 2) as u8;
                if by > 2 || (!predicates && bit(w, 47)) {
                    return None;
                }
                let (a, b) = (self.read(ra), self.b(w, form)?);
                let to = [Some(self.fresh()), predicates.then(|| self.fresh())];
                let with = self.condition(w, 39);
                self.steps.push(Step::Compare {
                    to,
                    x: Operand::new(a, at(54, 7), bit(w, 43)),
                    y: Operand::new(b, bit(w, 44), at(53, 6)),
                    flush: at(55, 47),
                    comparison: bits(w, 48, 4) as u8,
                    with,
                    by,
                    one: match (predicates, bit(w, 52)) {
                        (true, _) => 1,
                        (false, true) => 1f32.to_bits(),
                        (false, false) => u32::MAX,
                    },
                });
                let places = if predicates {
                    [bits(w, 3, 3), bits(w, 0, 3)].map(|p| Place::Predicate(p as u8))
                } else {
                    [Place::Register(rd as u8); 2]
                };
                for (place, slot) in places.into_iter().zip(to) {
                    if let Some(slot) = slot {
                        self.assign(place, slot, guard);
                    }
                }
            }
            Op::FmnmxR | Op::FmnmxI | Op::FmnmxC => {
                if bit(w, 47) {
                    return None;
                }
                let (a, b) = (self.read(ra), self.b(w, form)?);
                let least = self.condition(w, 39);
                self.add(
                    |to| Step::Extreme {
                        to,
                        x: Operand::new(a, bit(w, 46), bit(w, 48)),
                        y: Operand::new(b, bit(w, 49), bit(w, 45)),
                        flush: bit(w, 44),
                        least,
                    },
                    rd,
                    guard,
                );
            }
            _ => return None,
        }
        Some(())
    }

    fn add(&mut self, step: impl FnOnce(Slot) -> Step, register: u32, guard: Option<Condition>) {
        let to = self.fresh();
        self.steps.push(step(to));
        self.assign(Place::Register(register as u8), to, guard);
    }

    /// `TEXS` of a 2D texture or an array of them, by derivatives or of
    /// level 0; the fields as in `execute_texture`.
    fn texs(&mut self, w: u64) -> Option<()> {
        let encoding = bits(w, 53, 4);
        if !matches!(encoding, 1 | 2 | 7 | 8) {
            return None;
        }
        let array = encoding >= 7;
        let (d, e) = (bits(w, 0, 8), bits(w, 28, 8));
        let code = bits(w, 50, 3) as usize;
        let mask = if e == RZ {
            [1u8, 2, 4, 8, 3, 9, 10, 12][code]
        } else {
            *[7u8, 11, 13, 14, 15].get(code)?
        };
        let aligned = |register: u32| register == RZ || register.is_multiple_of(2);
        if (mask.count_ones() > 1 && !aligned(d)) || (mask.count_ones() > 3 && !aligned(e)) {
            return None;
        }
        let handle = self.buffer(self.env.texture_buffer_index, bits(w, 36, 13) * 4)?;
        let (a, b) = (bits(w, 8, 8), bits(w, 20, 8));
        // The layer and the first coordinate of an array are a pair.
        if array && !aligned(a) {
            return None;
        }
        let coordinates = [self.read(a + u32::from(array)), self.read(b)];
        let layer = array.then(|| self.read(a));
        let mut to = [None; 4];
        let mut index = 0;
        for (component, to) in to.iter_mut().enumerate() {
            if mask & (1 << component) != 0 {
                let (first, at) = if index < 2 {
                    (d, index)
                } else {
                    (e, index - 2)
                };
                let register = if first == RZ { RZ } else { first + at };
                let slot = self.fresh();
                *to = Some(slot);
                self.assign(Place::Register(register as u8), slot, None);
                index += 1;
            }
        }
        self.steps.push(Step::Sample {
            handle,
            coordinates,
            layer,
            derivatives: matches!(encoding, 1 | 7),
            to,
        });
        Some(())
    }
}
