/*
 * Horizon Emu: an AArch64 system mode for Unicorn.
 *
 * Unicorn proper hands every guest exception to a hook with its number alone.
 * Here the engine is a Cortex-A57 core whose EL2 and EL3 are the host: the
 * guest runs in Non-secure EL1 and EL0, exceptions taken to EL1 are entered as
 * the CPU enters them, and one taken to EL2 or EL3 ends the run with its
 * syndrome and addresses.
 */
#ifndef UNICORN_SYS_H
#define UNICORN_SYS_H

#include "cpu.h"
#include "uc_priv.h"

enum {
    UC_ARM64_SYS_CANCELED = 0,  /* kicked */
    UC_ARM64_SYS_EXCEPTION = 1, /* taken to EL2 or EL3 */
    UC_ARM64_SYS_DEBUG = 2,     /* breakpoint reached, or step done */
    UC_ARM64_SYS_YIELD = 3,     /* another core's turn */
    UC_ARM64_SYS_VTIMER = 4,    /* the virtual timer armed, which never fires */
};

void QEMU_NORETURN arm_sys_unmapped(CPUState *cs, vaddr addr, hwaddr paddr,
                                    MMUAccessType access_type,
                                    uintptr_t retaddr);
/* Takes the pending exception; true if it ends the run. */
bool arm_sys_exception(CPUState *cs);
/* Around each cpu_exec; true ends the run. */
bool arm_sys_before(CPUState *cs);
bool arm_sys_after(CPUState *cs, int ret);
/* Whether the host serves the register instead of the engine. */
bool arm_sys_traps(unsigned op0, unsigned op1, unsigned crn, unsigned crm,
                   unsigned op2);

#endif
