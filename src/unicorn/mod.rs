//! CPU backend for hosts that cannot run the guest natively: Unicorn's
//! (QEMU's) Cortex-A57, translated instruction by instruction, with its EL2
//! and EL3 being this module.
//!
//! `vendor/unicorn` has the *system mode* this needs added to it
//! (`qemu/target/arm/unicorn_sys.h`): exceptions to EL1 are entered as the
//! CPU enters them, and those to EL2 or EL3 end [`Vcpu::run`] with their
//! syndrome and addresses, as Hypervisor.framework reports them. The guest
//! runs with `HCR_EL2.{RW,TSC,TWI}` set. An access outside the mapped memory
//! is what a stage 2 fault is there.
//!
//! # Cores
//!
//! A Unicorn engine is one core, so each [`Vcpu`] is an engine and they share
//! the guest's memory. They take turns: one runs at a time, for at most about
//! [`SLICE`] while another waits. What a core does within its turn is
//! therefore atomic for the others, which makes exclusives and atomics right
//! without the translated code having to use the host's (the local monitor
//! is cleared at every entry, as an exception return clears it), and leaves
//! nobody running whose translations a broadcast `TLBI` or `IC` has to
//! withdraw: they are dropped before their core's next turn.
//!
//! # Not modelled
//!
//! Caches (memory is coherent; `IC` makes the cores fetch anew), and what
//! QEMU leaves out of the core: the PC alignment fault, and the timing of
//! instructions.

pub mod debug;

use std::cell::Cell;
use std::ffi::{CStr, c_int, c_void};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{fmt, ptr};

use serde::{Deserialize, Serialize};
use unicorn_sys as sys;

use crate::arm64::SysReg;

/// How long a core runs on while another waits for its turn.
const SLICE: Duration = Duration::from_millis(1);

/// A core's state as [`Vcpu::save_state`] takes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcpuState {
    pub x: [u64; 31],
    pub pc: u64,
    pub cpsr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    #[serde(with = "crate::snapshot::array")]
    pub q: [u128; 32],
    /// [`SAVED_SYS_REGS`] by encoding, with their values.
    pub sys: Vec<(u16, u64)>,
}

/// The EL0/EL1 system registers a snapshot saves, those the
/// Hypervisor.framework backend saves: translation, exception, thread,
/// context and virtual timer state.
pub const SAVED_SYS_REGS: [SysReg; 25] = [
    SysReg::new(3, 0, 1, 0, 0),  // SCTLR_EL1
    SysReg::new(3, 0, 1, 0, 2),  // CPACR_EL1
    SysReg::new(3, 0, 2, 0, 0),  // TTBR0_EL1
    SysReg::new(3, 0, 2, 0, 1),  // TTBR1_EL1
    SysReg::new(3, 0, 2, 0, 2),  // TCR_EL1
    SysReg::new(3, 0, 4, 0, 0),  // SPSR_EL1
    SysReg::new(3, 0, 4, 0, 1),  // ELR_EL1
    SysReg::new(3, 0, 4, 1, 0),  // SP_EL0
    SysReg::new(3, 0, 5, 1, 0),  // AFSR0_EL1
    SysReg::new(3, 0, 5, 1, 1),  // AFSR1_EL1
    SysReg::new(3, 0, 5, 2, 0),  // ESR_EL1
    SysReg::new(3, 0, 6, 0, 0),  // FAR_EL1
    SysReg::new(3, 0, 7, 4, 0),  // PAR_EL1
    SysReg::new(3, 0, 10, 2, 0), // MAIR_EL1
    SysReg::new(3, 0, 10, 3, 0), // AMAIR_EL1
    SysReg::new(3, 0, 12, 0, 0), // VBAR_EL1
    SysReg::new(3, 0, 13, 0, 1), // CONTEXTIDR_EL1
    SysReg::new(3, 0, 13, 0, 4), // TPIDR_EL1
    SysReg::new(3, 0, 14, 1, 0), // CNTKCTL_EL1
    SysReg::new(3, 2, 0, 0, 0),  // CSSELR_EL1
    SysReg::new(3, 3, 13, 0, 2), // TPIDR_EL0
    SysReg::new(3, 3, 13, 0, 3), // TPIDRRO_EL0
    SysReg::new(3, 3, 14, 3, 1), // CNTV_CTL_EL0
    SysReg::new(3, 3, 14, 3, 2), // CNTV_CVAL_EL0
    SysReg::new(3, 4, 4, 1, 0),  // SP_EL1
];

/// What the backend failed at. Named as the Hypervisor.framework backend's,
/// in whose place it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HvError {
    Engine {
        call: &'static str,
        code: c_int,
    },
    /// The core has no such system register.
    NoRegister(SysReg),
}

impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine { call, code } => {
                // SAFETY: the function takes any code and returns a static
                // string.
                let what = unsafe { CStr::from_ptr(sys::uc_strerror(*code)) };
                write!(f, "{call} failed: {} ({code})", what.to_string_lossy())
            }
            Self::NoRegister(register) => {
                write!(f, "the emulated core has no system register {register:?}")
            }
        }
    }
}

impl std::error::Error for HvError {}

fn check(call: &'static str, code: c_int) -> Result<(), HvError> {
    match code {
        0 => Ok(()),
        code => Err(HvError::Engine { call, code }),
    }
}

/// A poisoned lock here protects nothing a panic leaves half done.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An open engine, which other threads may kick and have flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Engine(*mut sys::uc_engine);

// SAFETY: other threads only call `uc_arm64_sys_kick` and
// `uc_arm64_sys_flush` through it, made for that, while the engine is open.
unsafe impl Send for Engine {}
// SAFETY: as above.
unsafe impl Sync for Engine {}

/// Every open engine of the process with its VM's identity. An engine is
/// closed only once it is no longer here.
static ENGINES: Mutex<Vec<(usize, Engine)>> = Mutex::new(Vec::new());

/// Opening an engine initializes state all engines share.
static OPENING: Mutex<()> = Mutex::new(());

/// Has every core fetch anew what the host changed among its instructions:
/// the host's counterpart of the guest's `IC IALLUIS`.
pub fn invalidate_instructions(_start: *const u8, _len: usize) {
    for (_, engine) in lock(&ENGINES).iter() {
        // SAFETY: engines in the list are open.
        unsafe { sys::uc_arm64_sys_flush(engine.0, 1) };
    }
}

/// Whose turn it is, in order of asking.
#[derive(Default)]
struct Turns {
    state: Mutex<TurnState>,
    changed: Condvar,
}

#[derive(Default)]
struct TurnState {
    next: u64,
    serving: u64,
    running: Option<Engine>,
}

impl Turns {
    fn take(&self, engine: Engine) -> Turn<'_> {
        let mut state = lock(&self.state);
        let ticket = state.next;
        state.next += 1;
        while state.serving != ticket {
            let (guard, wait) = self
                .changed
                .wait_timeout(state, SLICE)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if wait.timed_out()
                && state.serving != ticket
                && let Some(running) = state.running
            {
                // SAFETY: an engine whose turn it is, is open.
                unsafe { sys::uc_arm64_sys_kick(running.0, 1) };
            }
        }
        state.running = Some(engine);
        Turn(self)
    }
}

/// A core's turn, until dropped.
struct Turn<'a>(&'a Turns);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.running = None;
        state.serving += 1;
        drop(state);
        self.0.changed.notify_all();
    }
}

struct Mapping {
    host: *mut u8,
    ipa: u64,
    size: usize,
}

/// A virtual machine: memory, and the cores' turns.
pub struct Vm {
    mappings: Mutex<Vec<Mapping>>,
    turns: Arc<Turns>,
    _period: TimerPeriod,
}

// SAFETY: the pointers in `mappings` are only handed to the engines, by the
// contract of `Vm::map` valid for as long as the VM.
unsafe impl Send for Vm {}
// SAFETY: as above; the rest is locks.
unsafe impl Sync for Vm {}

impl Vm {
    pub fn new() -> Result<Self, HvError> {
        Ok(Self {
            mappings: Mutex::default(),
            turns: Arc::default(),
            _period: TimerPeriod::new(),
        })
    }

    /// Maps host memory at guest-physical address `ipa` with all
    /// permissions, for the vCPUs made after.
    ///
    /// # Safety
    ///
    /// `host..host + size` must be page-aligned, readable and writable, and
    /// stay mapped until the VM is dropped.
    pub unsafe fn map(&self, host: *mut u8, ipa: u64, size: usize) -> Result<(), HvError> {
        lock(&self.mappings).push(Mapping { host, ipa, size });
        Ok(())
    }

    fn identity(&self) -> usize {
        Arc::as_ptr(&self.turns) as usize
    }
}

/// Windows' timers go by a tick of up to 15.6 ms unless asked for finer
/// ones, which would make a turn many times [`SLICE`].
struct TimerPeriod;

#[cfg(windows)]
#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

impl TimerPeriod {
    fn new() -> Self {
        #[cfg(windows)]
        // SAFETY: paired with the call in `drop`.
        unsafe {
            timeBeginPeriod(1)
        };
        #[cfg(windows)]
        refuse_throttling();
        Self
    }
}

impl Drop for TimerPeriod {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: paired with the call in `new`.
        unsafe {
            timeEndPeriod(1)
        };
    }
}

/// Windows 11 takes the finer timers back from a program that is not in
/// front, and may run it at a low clock: the guest then stands still half of
/// the time. This has it treated alike wherever its window is. Windows that
/// do not know the request refuse it, and do not throttle so either.
#[cfg(windows)]
fn refuse_throttling() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    let set = |mask| {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: 0,
        };
        // SAFETY: the pointer and the size are those of `state`.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of_val(&state) as u32,
            )
        };
    };
    // One at a time: Windows 10 knows only the first.
    set(PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
    set(PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
}

/// Identifies a vCPU from any thread, for [`VcpuHandle::kick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VcpuHandle(Engine);

impl VcpuHandle {
    /// Forces the vCPU out of [`Vcpu::run`] with [`Exit::Canceled`]. If it is
    /// not running, its next `run` returns at once instead, so a kick is
    /// never lost. The vCPU must still exist.
    pub fn kick(self) -> Result<(), HvError> {
        // SAFETY: the vCPU exists, so its engine is open.
        unsafe { sys::uc_arm64_sys_kick(self.0.0, 0) };
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Exit {
    /// Another thread called [`VcpuHandle::kick`], or it is another core's
    /// turn.
    Canceled,
    /// The guest took an exception to the hypervisor. `syndrome` is in
    /// `ESR_EL2` format; the addresses are meaningful for aborts only.
    Exception {
        syndrome: u64,
        virtual_address: u64,
        physical_address: u64,
    },
    /// Never given here: the virtual timer is not modelled.
    VtimerActivated,
    Unknown(u32),
}

/// How a run ended, for [`debug::GuestDebug`] too.
enum Ended {
    Exit(Exit),
    /// On a breakpoint, or after the instruction stepped; `entered` if that
    /// entered an exception handler.
    Debug { entered: bool },
}

/// What the engine's broadcasts need, at an address that stays.
struct Broadcast {
    vm: usize,
    own: Cell<*mut sys::uc_engine>,
}

/// The guest's Inner Shareable maintenance, for the VM's other cores. None
/// of them is running, and each looks before it runs again.
extern "C" fn broadcast(opaque: *mut c_void, instruction_cache: c_int) {
    // SAFETY: `opaque` is the `Broadcast` of the vCPU whose thread this is.
    let from = unsafe { &*opaque.cast::<Broadcast>() };
    for (vm, engine) in lock(&ENGINES).iter() {
        if *vm == from.vm && engine.0 != from.own.get() {
            // SAFETY: engines in the list are open.
            unsafe { sys::uc_arm64_sys_flush(engine.0, instruction_cache) };
        }
    }
}

/// A virtual CPU. It stays on the thread that created it: the engine is not
/// to be used by two at once, which the pointer enforces by making this type
/// `!Send`.
pub struct Vcpu<'vm> {
    engine: *mut sys::uc_engine,
    vm: &'vm Vm,
    ran: Cell<Duration>,
    _broadcast: Box<Broadcast>,
}

impl<'vm> Vcpu<'vm> {
    pub fn new(vm: &'vm Vm) -> Result<Self, HvError> {
        let shared = Box::new(Broadcast {
            vm: vm.identity(),
            own: Cell::new(ptr::null_mut()),
        });
        let mut engine = ptr::null_mut();
        {
            let _opening = lock(&OPENING);
            // SAFETY: the out-pointer is valid, and the boxed `Broadcast`
            // outlives the engine.
            check("uc_arm64_sys_open", unsafe {
                sys::uc_arm64_sys_open(&mut engine, broadcast, (&raw const *shared as *mut Broadcast).cast())
            })?;
        }
        shared.own.set(engine);
        let vcpu = Self {
            engine,
            vm,
            ran: Cell::new(Duration::ZERO),
            _broadcast: shared,
        };
        for mapping in lock(&vm.mappings).iter() {
            // SAFETY: by the contract of `Vm::map`, valid as long as `vm`,
            // which this borrows.
            check("uc_mem_map_ptr", unsafe {
                sys::uc_mem_map_ptr(
                    engine,
                    mapping.ipa,
                    mapping.size as u64,
                    sys::UC_PROT_ALL,
                    mapping.host.cast(),
                )
            })?;
        }
        lock(&ENGINES).push((vm.identity(), Engine(engine)));
        Ok(vcpu)
    }

    /// Sets the level of the IRQ input for the next [`Vcpu::run`] only.
    pub fn set_pending_irq(&self, pending: bool) -> Result<(), HvError> {
        // SAFETY: the engine is open and this thread's.
        unsafe { sys::uc_arm64_sys_set_irq(self.engine, pending.into()) };
        Ok(())
    }

    pub fn handle(&self) -> VcpuHandle {
        VcpuHandle(Engine(self.engine))
    }

    /// Reads `X<index>`; index 31 is XZR.
    pub fn gpr(&self, index: u8) -> Result<u64, HvError> {
        match general_register(index) {
            Some(register) => self.reg(register),
            None => Ok(0),
        }
    }

    /// Writes `X<index>`; index 31 is XZR.
    pub fn set_gpr(&self, index: u8, value: u64) -> Result<(), HvError> {
        match general_register(index) {
            Some(register) => self.set_reg(register, value),
            None => Ok(()),
        }
    }

    pub fn pc(&self) -> Result<u64, HvError> {
        self.reg(sys::UC_ARM64_REG_PC)
    }

    pub fn set_pc(&self, value: u64) -> Result<(), HvError> {
        self.set_reg(sys::UC_ARM64_REG_PC, value)
    }

    pub fn pstate(&self) -> Result<u64, HvError> {
        // SAFETY: the engine is open and this thread's.
        Ok(unsafe { sys::uc_arm64_sys_pstate(self.engine) })
    }

    pub fn set_pstate(&self, value: u64) -> Result<(), HvError> {
        // SAFETY: the engine is open and this thread's.
        unsafe { sys::uc_arm64_sys_set_pstate(self.engine, value) };
        Ok(())
    }

    /// Takes the synchronous external abort a bus error gives the core at
    /// the instruction it is on, to EL1 in the guest's own vectors, as the
    /// CPU would: `ESR_EL1` (data abort from a lower or the same EL, fault
    /// status 0x10, `WnR` for a store), `FAR_EL1` = `address`, `ELR_EL1` =
    /// the instruction, `SPSR_EL1` = the current PSTATE; then EL1 on
    /// `SP_EL1` with all of `DAIF` masked at the synchronous vector (Arm
    /// ARM D1.10.2). On the console a store's error may arrive later as an
    /// SError instead, since stores to devices are posted; here both kinds
    /// of access abort at once, a simplification.
    pub fn take_external_abort(&self, address: u64, is_write: bool) -> Result<(), HvError> {
        const MODE_EL1H: u64 = 0b0101;
        const DFSC_EXTERNAL_ABORT: u64 = 0x10;
        let pstate = self.pstate()?;
        let (class, vector) = match pstate & 0xF {
            0 => (0x24, 0x400),
            _ if pstate & 1 != 0 => (0x25, 0x200),
            _ => (0x25, 0x000),
        };
        let write_not_read = if is_write { 1 << 6 } else { 0 };
        let syndrome = class << 26 | 1 << 25 | write_not_read | DFSC_EXTERNAL_ABORT;
        self.set_sys_reg(SysReg::ESR_EL1, syndrome)?;
        self.set_sys_reg(SysReg::FAR_EL1, address)?;
        self.set_sys_reg(SysReg::ELR_EL1, self.pc()?)?;
        self.set_sys_reg(SysReg::SPSR_EL1, pstate)?;
        self.set_pstate(0xF << 6 | MODE_EL1H)?;
        self.set_pc(self.sys_reg(SysReg::VBAR_EL1)?.wrapping_add(vector))
    }

    pub fn sys_reg(&self, register: SysReg) -> Result<u64, HvError> {
        let mut value = 0;
        // SAFETY: the engine is open and this thread's; `value` is valid.
        match unsafe { sys::uc_arm64_sys_read(self.engine, register.0, &mut value) } {
            0 => Err(HvError::NoRegister(register)),
            _ => Ok(value),
        }
    }

    pub fn set_sys_reg(&self, register: SysReg, value: u64) -> Result<(), HvError> {
        // SAFETY: the engine is open and this thread's.
        match unsafe { sys::uc_arm64_sys_write(self.engine, register.0, value) } {
            0 => Err(HvError::NoRegister(register)),
            _ => Ok(()),
        }
    }

    /// `V<index>` (`Q<index>`), 0 to 31.
    pub fn simd_reg(&self, index: u8) -> Result<u128, HvError> {
        assert!(index < 32);
        let mut value = [0u64; 2];
        // SAFETY: the engine is open and this thread's; `value` is a valid
        // buffer of the register's 16 bytes, low half first.
        check("uc_reg_read", unsafe {
            sys::uc_reg_read(
                self.engine,
                sys::UC_ARM64_REG_Q0 + c_int::from(index),
                value.as_mut_ptr().cast(),
            )
        })?;
        Ok(u128::from(value[1]) << 64 | u128::from(value[0]))
    }

    pub fn set_simd_reg(&self, index: u8, value: u128) -> Result<(), HvError> {
        assert!(index < 32);
        let value = [value as u64, (value >> 64) as u64];
        // SAFETY: as for the read.
        check("uc_reg_write", unsafe {
            sys::uc_reg_write(
                self.engine,
                sys::UC_ARM64_REG_Q0 + c_int::from(index),
                value.as_ptr().cast(),
            )
        })
    }

    /// Everything of the core's architectural state that a running guest
    /// can have changed and the engine holds: the general and SIMD
    /// registers, PSTATE, FPCR/FPSR and [`SAVED_SYS_REGS`]. Not the debug
    /// registers, which [`debug::GuestDebug`] shadows, nor the physical
    /// timer, which the machine emulates.
    pub fn save_state(&self) -> Result<VcpuState, HvError> {
        let mut state = VcpuState::default();
        for (index, register) in (0u8..).zip(&mut state.x) {
            *register = self.gpr(index)?;
        }
        state.pc = self.pc()?;
        state.cpsr = self.pstate()?;
        state.fpcr = self.reg32(sys::UC_ARM64_REG_FPCR)?;
        state.fpsr = self.reg32(sys::UC_ARM64_REG_FPSR)?;
        for (index, register) in (0u8..).zip(&mut state.q) {
            *register = self.simd_reg(index)?;
        }
        state.sys = SAVED_SYS_REGS
            .iter()
            .map(|&register| Ok((register.0, self.sys_reg(register)?)))
            .collect::<Result<_, HvError>>()?;
        Ok(state)
    }

    /// Puts back what [`Vcpu::save_state`] returned.
    pub fn load_state(&self, state: &VcpuState) -> Result<(), HvError> {
        for (index, &register) in (0u8..).zip(&state.x) {
            self.set_gpr(index, register)?;
        }
        self.set_pc(state.pc)?;
        self.set_pstate(state.cpsr)?;
        self.set_reg32(sys::UC_ARM64_REG_FPCR, state.fpcr)?;
        self.set_reg32(sys::UC_ARM64_REG_FPSR, state.fpsr)?;
        for (index, &register) in (0u8..).zip(&state.q) {
            self.set_simd_reg(index, register)?;
        }
        for &(register, value) in &state.sys {
            self.set_sys_reg(SysReg(register), value)?;
        }
        Ok(())
    }

    /// How long the guest's code has run on this vCPU since it was made:
    /// the time it had its turn.
    pub fn exec_time(&self) -> Result<Duration, HvError> {
        Ok(self.ran.get())
    }

    /// Runs the guest until it exits to the hypervisor.
    pub fn run(&self) -> Result<Exit, HvError> {
        Ok(match self.run_until()? {
            Ended::Exit(exit) => exit,
            // Only `debug` arms what ends a run so.
            Ended::Debug { .. } => Exit::Unknown(sys::UC_ARM64_SYS_DEBUG as u32),
        })
    }

    fn run_until(&self) -> Result<Ended, HvError> {
        let (mut syndrome, mut virtual_address, mut physical_address) = (0, 0, 0);
        let turn = self.vm.turns.take(Engine(self.engine));
        let entered = Instant::now();
        // SAFETY: the engine is open and this thread's; the out-pointers are
        // valid.
        let reason = unsafe {
            sys::uc_arm64_sys_run(
                self.engine,
                &mut syndrome,
                &mut virtual_address,
                &mut physical_address,
            )
        };
        self.ran.set(self.ran.get() + entered.elapsed());
        // The level is for one entry.
        self.set_pending_irq(false)?;
        drop(turn);
        Ok(match reason {
            sys::UC_ARM64_SYS_CANCELED | sys::UC_ARM64_SYS_YIELD => Ended::Exit(Exit::Canceled),
            sys::UC_ARM64_SYS_EXCEPTION => Ended::Exit(Exit::Exception {
                syndrome,
                virtual_address,
                physical_address,
            }),
            sys::UC_ARM64_SYS_VTIMER => Ended::Exit(Exit::VtimerActivated),
            sys::UC_ARM64_SYS_DEBUG => Ended::Debug {
                entered: syndrome != 0,
            },
            code => {
                return Err(HvError::Engine {
                    call: "uc_arm64_sys_run",
                    code: -code,
                });
            }
        })
    }

    fn reg(&self, register: c_int) -> Result<u64, HvError> {
        let mut value = 0u64;
        // SAFETY: the engine is open and this thread's; the registers read
        // so are 64 bits wide.
        check("uc_reg_read", unsafe {
            sys::uc_reg_read(self.engine, register, (&raw mut value).cast())
        })?;
        Ok(value)
    }

    fn set_reg(&self, register: c_int, value: u64) -> Result<(), HvError> {
        // SAFETY: as for `reg`.
        check("uc_reg_write", unsafe {
            sys::uc_reg_write(self.engine, register, (&raw const value).cast())
        })
    }

    fn reg32(&self, register: c_int) -> Result<u64, HvError> {
        let mut value = 0u32;
        // SAFETY: the engine is open and this thread's; the registers read
        // so are 32 bits wide.
        check("uc_reg_read", unsafe {
            sys::uc_reg_read(self.engine, register, (&raw mut value).cast())
        })?;
        Ok(value.into())
    }

    fn set_reg32(&self, register: c_int, value: u64) -> Result<(), HvError> {
        let value = value as u32;
        // SAFETY: as for `reg32`.
        check("uc_reg_write", unsafe {
            sys::uc_reg_write(self.engine, register, (&raw const value).cast())
        })
    }
}

/// Unicorn's name of `X<index>`, whose last two stand apart; `None` for XZR.
fn general_register(index: u8) -> Option<c_int> {
    match index {
        0..=28 => Some(sys::UC_ARM64_REG_X0 + c_int::from(index)),
        29 => Some(sys::UC_ARM64_REG_X29),
        30 => Some(sys::UC_ARM64_REG_X30),
        31 => None,
        _ => panic!("no register X{index}"),
    }
}

impl Drop for Vcpu<'_> {
    fn drop(&mut self) {
        lock(&ENGINES).retain(|(_, engine)| engine.0 != self.engine);
        // SAFETY: open until here, and no longer in the list other threads
        // take engines from.
        unsafe { sys::uc_close(self.engine) };
    }
}
