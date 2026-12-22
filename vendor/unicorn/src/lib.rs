//! The few functions of Unicorn that Horizon Emu calls, bound by hand: those
//! of the AArch64 system mode (`qemu/target/arm/unicorn_sys.h`) and what
//! maps memory and closes an engine.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
pub struct uc_engine {
    _private: [u8; 0],
}

pub const UC_PROT_ALL: u32 = 7;

pub const UC_ARM64_SYS_CANCELED: c_int = 0;
pub const UC_ARM64_SYS_EXCEPTION: c_int = 1;
pub const UC_ARM64_SYS_DEBUG: c_int = 2;
pub const UC_ARM64_SYS_YIELD: c_int = 3;
pub const UC_ARM64_SYS_VTIMER: c_int = 4;

pub const UC_ARM64_REG_X29: c_int = 1;
pub const UC_ARM64_REG_X30: c_int = 2;
pub const UC_ARM64_REG_X0: c_int = 199;
pub const UC_ARM64_REG_Q0: c_int = 104;
pub const UC_ARM64_REG_PC: c_int = 260;
pub const UC_ARM64_REG_FPCR: c_int = 291;
pub const UC_ARM64_REG_FPSR: c_int = 292;

unsafe extern "C" {
    pub fn uc_close(uc: *mut uc_engine) -> c_int;
    pub fn uc_strerror(code: c_int) -> *const c_char;
    pub fn uc_mem_map_ptr(
        uc: *mut uc_engine,
        address: u64,
        size: u64,
        perms: u32,
        ptr: *mut c_void,
    ) -> c_int;
    pub fn uc_reg_read(uc: *mut uc_engine, register: c_int, value: *mut c_void) -> c_int;
    pub fn uc_reg_write(uc: *mut uc_engine, register: c_int, value: *const c_void) -> c_int;

    pub fn uc_arm64_sys_open(
        out: *mut *mut uc_engine,
        broadcast: extern "C" fn(opaque: *mut c_void, instruction_cache: c_int),
        opaque: *mut c_void,
    ) -> c_int;
    /// One of `UC_ARM64_SYS_*`, or a negative error.
    pub fn uc_arm64_sys_run(
        uc: *mut uc_engine,
        syndrome: *mut u64,
        virtual_address: *mut u64,
        physical_address: *mut u64,
    ) -> c_int;
    pub fn uc_arm64_sys_kick(uc: *mut uc_engine, preempt: c_int);
    pub fn uc_arm64_sys_flush(uc: *mut uc_engine, instruction_cache: c_int);
    pub fn uc_arm64_sys_set_irq(uc: *mut uc_engine, level: c_int);
    pub fn uc_arm64_sys_pstate(uc: *mut uc_engine) -> u64;
    pub fn uc_arm64_sys_set_pstate(uc: *mut uc_engine, value: u64);
    /// Nonzero if there is such a register.
    pub fn uc_arm64_sys_read(uc: *mut uc_engine, encoding: u16, value: *mut u64) -> c_int;
    pub fn uc_arm64_sys_write(uc: *mut uc_engine, encoding: u16, value: u64) -> c_int;
    pub fn uc_arm64_sys_step(uc: *mut uc_engine, enable: c_int);
    pub fn uc_arm64_sys_breakpoint(uc: *mut uc_engine, address: u64, insert: c_int);
}
