//! Host-controlled breakpoints and single-step for one guest vCPU.
//!
//! The engine stops before an instruction it was told to and after a single
//! one when asked, which the guest has no way to see: nothing of it is in
//! the guest's memory or registers. The guest's own debug registers are
//! shadowed as the Hypervisor.framework backend shadows them: the guest
//! reads back what it wrote, and its hardware breakpoints, watchpoints and
//! software step do not function. Its `BRK` does, the engine taking it to
//! EL1 as the CPU would.

use super::{Ended, Exit, HvError, Vcpu, sys};
use crate::arm64::SysReg;

/// `SS`, `TDCC`, `KDE`, `HDE` and `MDE`: writable whatever the OS Lock state.
const MDSCR_CONTROL: u64 = 0xF001;
/// `ERR`, `SC2`, `TDA`, `INTdis`, `TXU`, `RXO`, `TXfull` and `RXfull`: state
/// the architecture makes writable only while the OS Lock is set, so that an
/// OS can save and restore it; read-only otherwise.
const MDSCR_SAVE_RESTORE: u64 = 0x6CE8_0040;
/// `OSLSR_EL1.OSLM`: the OS Lock is implemented and controlled by `OSLAR_EL1`.
const OSLSR_OSLM: u64 = 1 << 3;
const OSLSR_OSLK: u64 = 1 << 1;
const MDSCR_EL1: SysReg = SysReg::new(2, 0, 0, 2, 2);
const OSLSR_EL1: SysReg = SysReg::new(2, 0, 1, 1, 4);
/// `DBGBVRn`, `DBGBCRn`, `DBGWVRn` and `DBGWCRn_EL1` are `S2_0_C0_Cn_{4..=7}`.
const BREAKPOINT_CONTROL_KIND: usize = 1;
/// The architecture allows up to 16 breakpoints and 16 watchpoints.
const MAX_REGISTERS: usize = 16;
/// What a Cortex-A57 has (`ID_AA64DFR0_EL1.{BRPs,WRPs}`).
const BREAKPOINTS: usize = 6;
const WATCHPOINTS: usize = 4;

/// Why [`GuestDebug::run`] returned.
#[derive(Debug, Clone, Copy)]
pub enum DebugExit {
    /// The guest is about to execute the instruction at an armed breakpoint.
    /// `pc` is that address; nothing of the instruction has executed and all
    /// guest state is as the guest left it.
    Breakpoint { pc: u64 },
    /// A step requested with [`GuestDebug::request_step`] finished; `pc` is
    /// the next instruction. With `exception_entry` the stepped instruction
    /// entered a guest exception handler (it was an `SVC`, it faulted, or an
    /// interrupt preempted it) and `pc` is the handler's first instruction.
    Step { pc: u64, exception_entry: bool },
    /// This module handled the exit itself (it stepped the guest off a
    /// breakpoint, or handed a guest `BRK` to the guest). Nothing to service:
    /// call [`GuestDebug::run`] again.
    Serviced,
    /// Not a debug event; service it as if it came from [`Vcpu::run`].
    Guest(Exit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakpointError {
    /// A64 instructions are word-aligned; the address can never match.
    Unaligned,
    /// Every breakpoint register of the CPU is in use.
    NoFreeRegister,
}

impl std::fmt::Display for BreakpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unaligned => write!(f, "breakpoint address is not a multiple of 4"),
            Self::NoFreeRegister => write!(f, "all hardware breakpoints are in use"),
        }
    }
}

impl std::error::Error for BreakpointError {}

/// What the guest last wrote to the registers it no longer owns: the part
/// of a core's state that [`GuestDebug`] holds, which a snapshot saves.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GuestRegisters {
    mdscr: u64,
    /// `OSLSR_EL1.OSLK`.
    os_lock: bool,
    /// Indexed by register kind (`op2 - 4`), then by `n`.
    debug: [[u64; MAX_REGISTERS]; 4],
}

/// Debug state of one vCPU: the host's breakpoints and step requests, and
/// the guest's view of the debug registers.
///
/// Create it right after the [`Vcpu`], enter the guest only through
/// [`GuestDebug::run`], and route trapped accesses to debug registers to
/// [`GuestDebug::read_register`] and [`GuestDebug::write_register`].
#[derive(Debug)]
pub struct GuestDebug {
    guest: GuestRegisters,
    breakpoints: [Option<u64>; BREAKPOINTS],
    /// What the engine stops at now.
    armed: [Option<u64>; BREAKPOINTS],
    step: bool,
    /// PC of the last reported stop while the guest has not moved on;
    /// breakpoints there do not fire again for the first instruction.
    stopped_at: Option<u64>,
    /// PC of a step that left the guest for another reason than its end:
    /// if the guest is elsewhere by the next entry, the host carried the
    /// instruction out.
    interrupted: Option<u64>,
}

impl GuestDebug {
    /// Takes the debug registers of `vcpu` away from the guest, which finds
    /// them as after a cold reset: zero, with the OS Lock set.
    pub fn attach(_vcpu: &Vcpu) -> Result<Self, HvError> {
        Ok(Self {
            guest: GuestRegisters {
                mdscr: 0,
                os_lock: true,
                debug: [[0; MAX_REGISTERS]; 4],
            },
            breakpoints: [None; BREAKPOINTS],
            armed: [None; BREAKPOINTS],
            step: false,
            stopped_at: None,
            interrupted: None,
        })
    }

    /// Number of registers of `kind` the CPU has.
    fn register_count(&self, kind: usize) -> usize {
        if kind <= BREAKPOINT_CONTROL_KIND {
            BREAKPOINTS
        } else {
            WATCHPOINTS
        }
    }

    /// How many breakpoints can be armed at once on this CPU.
    pub fn breakpoint_capacity(&self) -> usize {
        BREAKPOINTS
    }

    /// Addresses of the armed breakpoints.
    pub fn breakpoints(&self) -> impl Iterator<Item = u64> + '_ {
        self.breakpoints.iter().flatten().copied()
    }

    /// Arms a breakpoint on the guest virtual address `address`, for EL1 and
    /// EL0. It takes effect at the next [`GuestDebug::run`]. Arming an
    /// address twice is the same as arming it once.
    pub fn add_breakpoint(&mut self, address: u64) -> Result<(), BreakpointError> {
        if !address.is_multiple_of(4) {
            return Err(BreakpointError::Unaligned);
        }
        if self.breakpoints.contains(&Some(address)) {
            return Ok(());
        }
        let free = self
            .breakpoints
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(BreakpointError::NoFreeRegister)?;
        *free = Some(address);
        Ok(())
    }

    /// Disarms the breakpoint on `address`; `false` if there was none.
    pub fn remove_breakpoint(&mut self, address: u64) -> bool {
        match self
            .breakpoints
            .iter_mut()
            .find(|slot| **slot == Some(address))
        {
            Some(slot) => {
                *slot = None;
                true
            }
            None => false,
        }
    }

    /// Makes [`GuestDebug::run`] execute a single instruction and report
    /// [`DebugExit::Step`]. The request stays in force across other exits
    /// (including a [`DebugExit::Breakpoint`] on the instruction to step)
    /// until the step is reported or cancelled.
    pub fn request_step(&mut self) {
        self.step = true;
    }

    /// Withdraws a step request that has not been reported yet.
    pub fn cancel_step(&mut self) {
        self.step = false;
    }

    /// Whether the next [`GuestDebug::run`] silently steps the guest off a
    /// breakpoint it already reported. An interrupt taken on that entry
    /// preempts the instruction, and the breakpoint is reported a second time
    /// when the handler returns to it; a caller that wants one report per
    /// executed instruction holds its pending interrupts back for that run.
    pub fn wants_interrupts_deferred(&self, vcpu: &Vcpu) -> Result<bool, HvError> {
        if self.step || self.stopped_at.is_none() {
            return Ok(false);
        }
        let pc = vcpu.pc()?;
        Ok(self.interrupted.is_none_or(|from| from == pc) && self.on_reported_breakpoint(pc))
    }

    fn on_reported_breakpoint(&self, pc: u64) -> bool {
        self.stopped_at == Some(pc) && self.breakpoints.contains(&Some(pc))
    }

    /// Ends the step in flight with the guest at `pc`.
    fn step_completed(&mut self, pc: u64, exception_entry: bool) -> DebugExit {
        self.stopped_at = None;
        if !self.step {
            return DebugExit::Serviced;
        }
        self.step = false;
        self.stopped_at = Some(pc);
        DebugExit::Step {
            pc,
            exception_entry,
        }
    }

    /// Enters the guest once, like [`Vcpu::run`], with the breakpoints armed
    /// and a requested step applied.
    ///
    /// Resuming from a reported [`DebugExit::Breakpoint`] or
    /// [`DebugExit::Step`] never reports a breakpoint on the instruction the
    /// guest stopped at: that instruction is stepped with its breakpoint off
    /// (reported as [`DebugExit::Serviced`] unless a step was requested), and
    /// the breakpoint is live again from the next instruction on, including
    /// for a branch back to the same address.
    pub fn run(&mut self, vcpu: &Vcpu) -> Result<DebugExit, HvError> {
        // With nothing carried over from earlier exits the PC does not matter.
        let mut stepping = false;
        if self.step || self.stopped_at.is_some() || self.interrupted.is_some() {
            let pc = vcpu.pc()?;
            if self.interrupted.take().is_some_and(|from| from != pc) {
                return Ok(self.step_completed(pc, false));
            }
            stepping = self.step || self.on_reported_breakpoint(pc);
            if stepping {
                // A breakpoint comes before the instruction it is on.
                if self.stopped_at != Some(pc) && self.breakpoints.contains(&Some(pc)) {
                    self.stopped_at = Some(pc);
                    return Ok(DebugExit::Breakpoint { pc });
                }
                self.interrupted = Some(pc);
            }
        }
        if !stepping {
            self.stopped_at = None;
        }
        self.program(vcpu, stepping);
        Ok(match vcpu.run_until()? {
            Ended::Exit(exit) => DebugExit::Guest(exit),
            Ended::Debug { entered } => {
                let pc = vcpu.pc()?;
                if stepping {
                    self.interrupted = None;
                    self.step_completed(pc, entered)
                } else {
                    self.stopped_at = Some(pc);
                    DebugExit::Breakpoint { pc }
                }
            }
        })
    }

    /// Has the engine stop at the breakpoints, or, for a step, after one
    /// instruction whatever is on it.
    fn program(&mut self, vcpu: &Vcpu, stepping: bool) {
        for (armed, &wanted) in self.armed.iter_mut().zip(&self.breakpoints) {
            let wanted = wanted.filter(|_| !stepping);
            if *armed == wanted {
                continue;
            }
            for (address, insert) in [(*armed, 0), (wanted, 1)] {
                if let Some(address) = address {
                    // SAFETY: the engine is open and this thread's.
                    unsafe { sys::uc_arm64_sys_breakpoint(vcpu.engine, address, insert) };
                }
            }
            *armed = wanted;
        }
        // SAFETY: as above.
        unsafe { sys::uc_arm64_sys_step(vcpu.engine, stepping.into()) };
    }

    /// The shadow slot behind `DBGBVRn`/`DBGBCRn`/`DBGWVRn`/`DBGWCRn_EL1`.
    fn debug_slot(&self, register: SysReg) -> Option<(usize, usize)> {
        if register.op0() != 2 || register.op1() != 0 || register.crn() != 0 || register.op2() < 4 {
            return None;
        }
        let kind = usize::from(register.op2()) - 4;
        let index = usize::from(register.crm());
        (index < self.register_count(kind)).then_some((kind, index))
    }

    /// Value a trapped guest `MRS` of a debug register reads, or `None` if
    /// the register is not one of `MDSCR_EL1`, `OSLSR_EL1` and the
    /// breakpoint and watchpoint registers the CPU has.
    pub fn read_register(&self, register: SysReg) -> Option<u64> {
        match register {
            MDSCR_EL1 => Some(self.guest.mdscr),
            OSLSR_EL1 => Some(if self.guest.os_lock {
                OSLSR_OSLM | OSLSR_OSLK
            } else {
                OSLSR_OSLM
            }),
            _ => {
                let (kind, index) = self.debug_slot(register)?;
                Some(self.guest.debug[kind][index])
            }
        }
    }

    /// Applies a trapped guest `MSR` to a debug register, or returns `None`
    /// if the register is not one of `MDSCR_EL1`, `OSLAR_EL1` and the
    /// breakpoint and watchpoint registers the CPU has.
    pub fn write_register(&mut self, register: SysReg, value: u64) -> Option<()> {
        match register {
            MDSCR_EL1 => {
                let writable = if self.guest.os_lock {
                    MDSCR_CONTROL | MDSCR_SAVE_RESTORE
                } else {
                    MDSCR_CONTROL
                };
                self.guest.mdscr = self.guest.mdscr & !writable | value & writable;
            }
            SysReg::OSLAR_EL1 => self.guest.os_lock = value & 1 != 0,
            _ => {
                let (kind, index) = self.debug_slot(register)?;
                self.guest.debug[kind][index] = value;
            }
        }
        Some(())
    }

    /// The guest's view of the debug registers.
    pub fn guest_registers(&self) -> GuestRegisters {
        self.guest.clone()
    }

    /// Gives the guest back a view [`GuestDebug::guest_registers`] took;
    /// the hardware follows on the next entry.
    pub fn set_guest_registers(&mut self, guest: GuestRegisters) {
        self.guest = guest;
    }
}
