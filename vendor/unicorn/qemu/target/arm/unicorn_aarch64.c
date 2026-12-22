/* Unicorn Emulator Engine */
/* By Nguyen Anh Quynh <aquynh@gmail.com>, 2015 */
/* Modified for Unicorn Engine by Chen Huitao<chenhuitao@hfmrit.com>, 2020 */

#include "qemu/typedefs.h"
#include "unicorn/unicorn.h"
#include "sysemu/cpus.h"
#include "exec/exec-all.h"
#include "cpu.h"
#include "kvm-consts.h"
#include "unicorn_common.h"
#include "uc_priv.h"
#include "unicorn.h"

ARMCPU *cpu_aarch64_init(struct uc_struct *uc);

static void arm64_set_pc(struct uc_struct *uc, uint64_t address)
{
    ((CPUARMState *)uc->cpu->env_ptr)->pc = address;
}

static uint64_t arm64_get_pc(struct uc_struct *uc)
{
    return ((CPUARMState *)uc->cpu->env_ptr)->pc;
}

static void arm64_release(void *ctx)
{
    int i;
    TCGContext *tcg_ctx = (TCGContext *)ctx;
    ARMCPU *cpu = (ARMCPU *)tcg_ctx->uc->cpu;
    CPUTLBDesc *d = cpu->neg.tlb.d;
    CPUTLBDescFast *f = cpu->neg.tlb.f;
    CPUTLBDesc *desc;
    CPUTLBDescFast *fast;
    ARMELChangeHook *entry, *next;
    CPUARMState *env = &cpu->env;
    uint32_t nr;

    tlb_free_contexts(tcg_ctx->uc);
    release_common(ctx);
    for (i = 0; i < NB_MMU_MODES; i++) {
        desc = &(d[i]);
        fast = &(f[i]);
        g_free(desc->iotlb);
        g_free(fast->table);
    }

    QLIST_FOREACH_SAFE(entry, &cpu->pre_el_change_hooks, node, next)
    {
        QLIST_SAFE_REMOVE(entry, node);
        g_free(entry);
    }
    QLIST_FOREACH_SAFE(entry, &cpu->el_change_hooks, node, next)
    {
        QLIST_SAFE_REMOVE(entry, node);
        g_free(entry);
    }

    if (arm_feature(env, ARM_FEATURE_PMSA) &&
        arm_feature(env, ARM_FEATURE_V7)) {
        nr = cpu->pmsav7_dregion;
        if (nr) {
            if (arm_feature(env, ARM_FEATURE_V8)) {
                g_free(env->pmsav8.rbar[M_REG_NS]);
                g_free(env->pmsav8.rlar[M_REG_NS]);
                if (arm_feature(env, ARM_FEATURE_M_SECURITY)) {
                    g_free(env->pmsav8.rbar[M_REG_S]);
                    g_free(env->pmsav8.rlar[M_REG_S]);
                }
            } else {
                g_free(env->pmsav7.drbar);
                g_free(env->pmsav7.drsr);
                g_free(env->pmsav7.dracr);
            }
        }
    }
    if (arm_feature(env, ARM_FEATURE_M_SECURITY)) {
        nr = cpu->sau_sregion;
        if (nr) {
            g_free(env->sau.rbar);
            g_free(env->sau.rlar);
        }
    }

    g_free(cpu->cpreg_indexes);
    g_free(cpu->cpreg_values);
    g_free(cpu->cpreg_vmstate_indexes);
    g_free(cpu->cpreg_vmstate_values);
    g_hash_table_destroy(cpu->cp_regs);
}

static void reg_reset(struct uc_struct *uc)
{
    CPUArchState *env = uc->cpu->env_ptr;
    memset(env->xregs, 0, sizeof(env->xregs));

    env->pc = 0;
}

static uc_err read_cp_reg(CPUARMState *env, uc_arm64_cp_reg *cp)
{
    ARMCPU *cpu = ARM_CPU(env->uc->cpu);
    const ARMCPRegInfo *ri = get_arm_cp_reginfo(
        cpu->cp_regs, ENCODE_AA64_CP_REG(CP_REG_ARM64_SYSREG_CP, cp->crn,
                                         cp->crm, cp->op0, cp->op1, cp->op2));

    if (!ri) {
        return UC_ERR_ARG;
    }

    cp->val = read_raw_cp_reg(env, ri);

    return UC_ERR_OK;
}

static uc_err write_cp_reg(CPUARMState *env, uc_arm64_cp_reg *cp)
{
    ARMCPU *cpu = ARM_CPU(env->uc->cpu);
    const ARMCPRegInfo *ri = get_arm_cp_reginfo(
        cpu->cp_regs, ENCODE_AA64_CP_REG(CP_REG_ARM64_SYSREG_CP, cp->crn,
                                         cp->crm, cp->op0, cp->op1, cp->op2));

    if (!ri) {
        return UC_ERR_ARG;
    }

    if (ri->raw_writefn) {
        ri->raw_writefn(env, ri, cp->val);
    } else if (ri->writefn) {
        ri->writefn(env, ri, cp->val);
    } else {
        if (cpreg_field_is_64bit(ri)) {
            CPREG_FIELD64(env, ri) = cp->val;
        } else {
            CPREG_FIELD32(env, ri) = cp->val;
        }
    }

    return UC_ERR_OK;
}

DEFAULT_VISIBILITY
uc_err reg_read(void *_env, int mode, unsigned int regid, void *value,
                size_t *size)
{
    CPUARMState *env = _env;
    uc_err ret = UC_ERR_ARG;

    if (regid >= UC_ARM64_REG_V0 && regid <= UC_ARM64_REG_V31) {
        regid += UC_ARM64_REG_Q0 - UC_ARM64_REG_V0;
    }
    if (regid >= UC_ARM64_REG_X0 && regid <= UC_ARM64_REG_X28) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->xregs[regid - UC_ARM64_REG_X0];
    } else if (regid >= UC_ARM64_REG_W0 && regid <= UC_ARM64_REG_W30) {
        CHECK_REG_TYPE(uint32_t);
        *(uint32_t *)value = READ_DWORD(env->xregs[regid - UC_ARM64_REG_W0]);
    } else if (regid >= UC_ARM64_REG_Q0 && regid <= UC_ARM64_REG_Q31) { // FIXME
        CHECK_REG_TYPE(float64[2]);
        float64 *dst = (float64 *)value;
        uint32_t reg_index = regid - UC_ARM64_REG_Q0;
        dst[0] = env->vfp.zregs[reg_index].d[0];
        dst[1] = env->vfp.zregs[reg_index].d[1];
    } else if (regid >= UC_ARM64_REG_D0 && regid <= UC_ARM64_REG_D31) {
        CHECK_REG_TYPE(float64);
        *(float64 *)value = env->vfp.zregs[regid - UC_ARM64_REG_D0].d[0];
    } else if (regid >= UC_ARM64_REG_S0 && regid <= UC_ARM64_REG_S31) {
        CHECK_REG_TYPE(int32_t);
        *(int32_t *)value =
            READ_DWORD(env->vfp.zregs[regid - UC_ARM64_REG_S0].d[0]);
    } else if (regid >= UC_ARM64_REG_H0 && regid <= UC_ARM64_REG_H31) {
        CHECK_REG_TYPE(int16_t);
        *(int16_t *)value =
            READ_WORD(env->vfp.zregs[regid - UC_ARM64_REG_H0].d[0]);
    } else if (regid >= UC_ARM64_REG_B0 && regid <= UC_ARM64_REG_B31) {
        CHECK_REG_TYPE(int8_t);
        *(int8_t *)value =
            READ_BYTE_L(env->vfp.zregs[regid - UC_ARM64_REG_B0].d[0]);
    } else if (regid >= UC_ARM64_REG_ELR_EL0 && regid <= UC_ARM64_REG_ELR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->elr_el[regid - UC_ARM64_REG_ELR_EL0];
    } else if (regid >= UC_ARM64_REG_SP_EL0 && regid <= UC_ARM64_REG_SP_EL3) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->sp_el[regid - UC_ARM64_REG_SP_EL0];
    } else if (regid >= UC_ARM64_REG_ESR_EL0 && regid <= UC_ARM64_REG_ESR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->cp15.esr_el[regid - UC_ARM64_REG_ESR_EL0];
    } else if (regid >= UC_ARM64_REG_FAR_EL0 && regid <= UC_ARM64_REG_FAR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->cp15.far_el[regid - UC_ARM64_REG_FAR_EL0];
    } else if (regid >= UC_ARM64_REG_VBAR_EL0 &&
               regid <= UC_ARM64_REG_VBAR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        *(uint64_t *)value = env->cp15.vbar_el[regid - UC_ARM64_REG_VBAR_EL0];
    } else {
        switch (regid) {
        default:
            break;
        case UC_ARM64_REG_CPACR_EL1:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = env->cp15.cpacr_el1;
            break;
        case UC_ARM64_REG_TPIDR_EL0:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.tpidr_el[0];
            break;
        case UC_ARM64_REG_TPIDRRO_EL0:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.tpidrro_el[0];
            break;
        case UC_ARM64_REG_TPIDR_EL1:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.tpidr_el[1];
            break;
        case UC_ARM64_REG_X29:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->xregs[29];
            break;
        case UC_ARM64_REG_X30:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->xregs[30];
            break;
        case UC_ARM64_REG_PC:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->pc;
            break;
        case UC_ARM64_REG_WSP:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = READ_DWORD(env->xregs[31]);
            break;
        case UC_ARM64_REG_SP:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->xregs[31];
            break;
        case UC_ARM64_REG_NZCV:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = cpsr_read(env) & CPSR_NZCV;
            break;
        case UC_ARM64_REG_PSTATE:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = pstate_read(env);
            break;
        case UC_ARM64_REG_TTBR0_EL1:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.ttbr0_el[1];
            break;
        case UC_ARM64_REG_TTBR1_EL1:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.ttbr1_el[1];
            break;
        case UC_ARM64_REG_PAR_EL1:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.par_el[1];
            break;
        case UC_ARM64_REG_MAIR_EL1:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = env->cp15.mair_el[1];
            break;
        case UC_ARM64_REG_CP_REG:
            CHECK_REG_TYPE(uc_arm64_cp_reg);
            ret = read_cp_reg(env, (uc_arm64_cp_reg *)value);
            break;
        case UC_ARM64_REG_FPCR:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = vfp_get_fpcr(env);
            break;
        case UC_ARM64_REG_FPSR:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = vfp_get_fpsr(env);
            break;
        case UC_ARM64_REG_XZR:
            CHECK_REG_TYPE(uint64_t);
            *(uint64_t *)value = 0;
            break;
        case UC_ARM64_REG_WZR:
            CHECK_REG_TYPE(uint32_t);
            *(uint32_t *)value = 0;
            break;
        }
    }

    CHECK_RET_DEPRECATE(ret, regid);
    return ret;
}

DEFAULT_VISIBILITY
uc_err reg_write(void *_env, int mode, unsigned int regid, const void *value,
                 size_t *size, int *setpc)
{
    CPUARMState *env = _env;
    uc_err ret = UC_ERR_ARG;

    if (regid >= UC_ARM64_REG_V0 && regid <= UC_ARM64_REG_V31) {
        regid += UC_ARM64_REG_Q0 - UC_ARM64_REG_V0;
    }
    if (regid >= UC_ARM64_REG_X0 && regid <= UC_ARM64_REG_X28) {
        CHECK_REG_TYPE(uint64_t);
        env->xregs[regid - UC_ARM64_REG_X0] = *(uint64_t *)value;
    } else if (regid >= UC_ARM64_REG_W0 && regid <= UC_ARM64_REG_W30) {
        CHECK_REG_TYPE(uint32_t);
        WRITE_DWORD(env->xregs[regid - UC_ARM64_REG_W0], *(uint32_t *)value);
    } else if (regid >= UC_ARM64_REG_Q0 && regid <= UC_ARM64_REG_Q31) {
        CHECK_REG_TYPE(float64[2]);
        float64 *src = (float64 *)value;
        uint32_t reg_index = regid - UC_ARM64_REG_Q0;
        env->vfp.zregs[reg_index].d[0] = src[0];
        env->vfp.zregs[reg_index].d[1] = src[1];
    } else if (regid >= UC_ARM64_REG_D0 && regid <= UC_ARM64_REG_D31) {
        CHECK_REG_TYPE(float64);
        env->vfp.zregs[regid - UC_ARM64_REG_D0].d[0] = *(float64 *)value;
    } else if (regid >= UC_ARM64_REG_S0 && regid <= UC_ARM64_REG_S31) {
        CHECK_REG_TYPE(int32_t);
        WRITE_DWORD(env->vfp.zregs[regid - UC_ARM64_REG_S0].d[0],
                    *(int32_t *)value);
    } else if (regid >= UC_ARM64_REG_H0 && regid <= UC_ARM64_REG_H31) {
        CHECK_REG_TYPE(int16_t);
        WRITE_WORD(env->vfp.zregs[regid - UC_ARM64_REG_H0].d[0],
                   *(int16_t *)value);
    } else if (regid >= UC_ARM64_REG_B0 && regid <= UC_ARM64_REG_B31) {
        CHECK_REG_TYPE(int8_t);
        WRITE_BYTE_L(env->vfp.zregs[regid - UC_ARM64_REG_B0].d[0],
                     *(int8_t *)value);
    } else if (regid >= UC_ARM64_REG_ELR_EL0 && regid <= UC_ARM64_REG_ELR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        env->elr_el[regid - UC_ARM64_REG_ELR_EL0] = *(uint64_t *)value;
    } else if (regid >= UC_ARM64_REG_SP_EL0 && regid <= UC_ARM64_REG_SP_EL3) {
        CHECK_REG_TYPE(uint64_t);
        env->sp_el[regid - UC_ARM64_REG_SP_EL0] = *(uint64_t *)value;
    } else if (regid >= UC_ARM64_REG_ESR_EL0 && regid <= UC_ARM64_REG_ESR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        env->cp15.esr_el[regid - UC_ARM64_REG_ESR_EL0] = *(uint64_t *)value;
    } else if (regid >= UC_ARM64_REG_FAR_EL0 && regid <= UC_ARM64_REG_FAR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        env->cp15.far_el[regid - UC_ARM64_REG_FAR_EL0] = *(uint64_t *)value;
    } else if (regid >= UC_ARM64_REG_VBAR_EL0 &&
               regid <= UC_ARM64_REG_VBAR_EL3) {
        CHECK_REG_TYPE(uint64_t);
        env->cp15.vbar_el[regid - UC_ARM64_REG_VBAR_EL0] = *(uint64_t *)value;
    } else {
        switch (regid) {
        default:
            break;
        case UC_ARM64_REG_CPACR_EL1:
            CHECK_REG_TYPE(uint32_t);
            env->cp15.cpacr_el1 = *(uint32_t *)value;
            break;
        case UC_ARM64_REG_TPIDR_EL0:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.tpidr_el[0] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_TPIDRRO_EL0:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.tpidrro_el[0] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_TPIDR_EL1:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.tpidr_el[1] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_X29:
            CHECK_REG_TYPE(uint64_t);
            env->xregs[29] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_X30:
            CHECK_REG_TYPE(uint64_t);
            env->xregs[30] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_PC:
            CHECK_REG_TYPE(uint64_t);
            env->pc = *(uint64_t *)value;
            *setpc = 1;
            break;
        case UC_ARM64_REG_WSP:
            CHECK_REG_TYPE(uint32_t);
            WRITE_DWORD(env->xregs[31], (*(uint32_t *)value));
            break;
        case UC_ARM64_REG_SP:
            CHECK_REG_TYPE(uint64_t);
            env->xregs[31] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_NZCV:
            CHECK_REG_TYPE(uint32_t);
            cpsr_write(env, *(uint32_t *)value, CPSR_NZCV, CPSRWriteRaw);
            break;
        case UC_ARM64_REG_PSTATE:
            CHECK_REG_TYPE(uint32_t);
            pstate_write(env, *(uint32_t *)value);
            break;
        case UC_ARM64_REG_TTBR0_EL1:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.ttbr0_el[1] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_TTBR1_EL1:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.ttbr1_el[1] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_PAR_EL1:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.par_el[1] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_MAIR_EL1:
            CHECK_REG_TYPE(uint64_t);
            env->cp15.mair_el[1] = *(uint64_t *)value;
            break;
        case UC_ARM64_REG_CP_REG:
            CHECK_REG_TYPE(uc_arm64_cp_reg);
            ret = write_cp_reg(env, (uc_arm64_cp_reg *)value);
            arm_rebuild_hflags(env);
            break;
        case UC_ARM64_REG_FPCR:
            CHECK_REG_TYPE(uint32_t);
            vfp_set_fpcr(env, *(uint32_t *)value);
            break;
        case UC_ARM64_REG_FPSR:
            CHECK_REG_TYPE(uint32_t);
            vfp_set_fpsr(env, *(uint32_t *)value);
            break;
        case UC_ARM64_REG_XZR:
            CHECK_REG_TYPE(uint64_t);
            // no-ops actually
            break;
        case UC_ARM64_REG_WZR:
            CHECK_REG_TYPE(uint32_t);
            // no-ops actually
            break;
        }
    }

    CHECK_RET_DEPRECATE(ret, regid);
    return ret;
}

static int arm64_cpus_init(struct uc_struct *uc, const char *cpu_model)
{
    ARMCPU *cpu;

    cpu = cpu_aarch64_init(uc);
    if (cpu == NULL) {
        return -1;
    }

    return 0;
}

DEFAULT_VISIBILITY
void uc_init(struct uc_struct *uc)
{
    uc->reg_read = reg_read;
    uc->reg_write = reg_write;
    uc->reg_reset = reg_reset;
    uc->set_pc = arm64_set_pc;
    uc->get_pc = arm64_get_pc;
    uc->release = arm64_release;
    uc->cpus_init = arm64_cpus_init;
    uc->cpu_context_size = offsetof(CPUARMState, cpu_watchpoint);
    uc_common_init(uc);
}

/*
 * Horizon Emu: AArch64 system mode, see unicorn_sys.h.
 */
#include "unicorn_sys.h"
#include "internals.h"
#include "exec/exec-all.h"
#include "exec/helper-proto.h"

bool arm_sys_traps(unsigned op0, unsigned op1, unsigned crn, unsigned crm,
                   unsigned op2)
{
    if (op0 == 2) {
        return true; /* debug and trace */
    }
    if (op0 != 3) {
        return false;
    }
    switch (crn) {
    case 9: /* performance monitors */
        return true;
    case 11: /* implementation defined */
    case 15:
        return true;
    case 14:
        /*
         * Counters and timers, less CNTKCTL_EL1, CNTFRQ_EL0, CNTV_CTL_EL0
         * and CNTV_CVAL_EL0.
         */
        return !(crm == 1 && op1 == 0) && !(crm == 0 && op2 == 0) &&
               !(crm == 3 && op1 == 3 && op2 != 0);
    default:
        return false;
    }
}

bool arm_sys_exception(CPUState *cs)
{
    CPUARMState *env = &ARM_CPU(cs)->env;
    struct uc_arm64_sys *sys = &cs->uc->sys;

    if (env->exception.target_el == 1) {
        CPU_GET_CLASS(cs)->do_interrupt(cs);
        sys->entered = true;
        cs->exception_index = cs->singlestep_enabled ? EXCP_DEBUG : -1;
        /* Exception entry synchronizes the context. */
        HELPER(sys_context_sync)(env);
        return false;
    }
    sys->reason = UC_ARM64_SYS_EXCEPTION;
    sys->syndrome = env->exception.syndrome;
    if (cs->exception_index != EXCP_DATA_ABORT &&
        cs->exception_index != EXCP_PREFETCH_ABORT) {
        sys->vaddr = 0;
        sys->paddr = 0;
    } else {
        sys->vaddr = env->exception.vaddress;
    }
    cs->exception_index = -1;
    return true;
}

bool arm_sys_before(CPUState *cs)
{
    struct uc_arm64_sys *sys = &cs->uc->sys;

    /*
     * The engine's own exit flags were cleared just before; a request whose
     * flags that wiped out has to be seen here.
     */
    smp_mb();
    if (sys->flush_tb) {
        sys->flush_tb = 0;
        cs->uc->tb_flush(cs->uc);
    }
    if (sys->flush_tlb) {
        sys->flush_tlb = 0;
        tlb_flush(cs);
    }
    if (sys->vtimer) {
        sys->vtimer = 0;
        sys->reason = UC_ARM64_SYS_VTIMER;
        return true;
    }
    if (sys->kick) {
        sys->kick = 0;
        sys->reason = UC_ARM64_SYS_CANCELED;
        return true;
    }
    if (sys->preempt) {
        sys->preempt = 0;
        sys->reason = UC_ARM64_SYS_YIELD;
        return true;
    }
    return false;
}

bool arm_sys_after(CPUState *cs, int ret)
{
    struct uc_arm64_sys *sys = &cs->uc->sys;

    switch (ret) {
    case EXCP_HLT:
        return true; /* arm_sys_exception left the reason */
    case EXCP_DEBUG:
        sys->reason = UC_ARM64_SYS_DEBUG;
        /* Whether a step entered a handler instead of finishing. */
        sys->syndrome = sys->entered;
        return true;
    case EXCP_YIELD:
        sys->reason = UC_ARM64_SYS_YIELD;
        return true;
    default:
        return false;
    }
}

/* Register writes from outside that change how the guest translates. */
static void sys_changed(CPUARMState *env)
{
    tlb_flush(env_cpu(env));
    arm_rebuild_hflags(env);
}

static const ARMCPRegInfo *sys_reginfo(CPUARMState *env, uint16_t encoding)
{
    return get_arm_cp_reginfo(
        env_archcpu(env)->cp_regs,
        ENCODE_AA64_CP_REG(CP_REG_ARM64_SYSREG_CP, encoding >> 7 & 15,
                           encoding >> 3 & 15, encoding >> 14,
                           encoding >> 11 & 7, encoding & 7));
}

#define SYS_ENV(uc) (&ARM_CPU((uc)->cpu)->env)

DEFAULT_VISIBILITY
uc_err uc_arm64_sys_open(uc_engine **out,
                         void (*broadcast)(void *opaque, int instruction_cache),
                         void *opaque)
{
    uc_engine *uc;
    CPUARMState *env;
    uint64_t pc;
    uc_err err = uc_open(UC_ARCH_ARM64, UC_MODE_ARM, &uc);

    if (err) {
        return err;
    }
    if ((err = uc_ctl_set_cpu_model(uc, UC_CPU_ARM64_A57)) ||
        (err = uc_ctl_set_page_size(uc, 4096)) ||
        /* No address ends a run. */
        (err = uc_ctl_exits_enable(uc)) ||
        /* The first use of an engine is what makes its CPU. */
        (err = uc_reg_read(uc, UC_ARM64_REG_PC, &pc))) {
        uc_close(uc);
        return err;
    }
    env = SYS_ENV(uc);
    uc->sys.broadcast = broadcast;
    uc->sys.opaque = opaque;
    uc->sys.enabled = true;

    env->cp15.scr_el3 = SCR_NS | SCR_RW | SCR_HCE | 0x30;
    env->cp15.hcr_el2 = HCR_RW | HCR_TSC | HCR_TWI;
    env->cp15.c14_cntfrq = 19200000;
    aarch64_save_sp(env, arm_current_el(env));
    pstate_write(env, PSTATE_DAIF | PSTATE_MODE_EL1h);
    aarch64_restore_sp(env, 1);
    sys_changed(env);
    *out = uc;
    return UC_ERR_OK;
}

DEFAULT_VISIBILITY
int uc_arm64_sys_run(uc_engine *uc, uint64_t *syndrome, uint64_t *vaddr,
                     uint64_t *paddr)
{
    CPUARMState *env = SYS_ENV(uc);
    uc_err err;

    /* Entered by an exception return, which clears the local monitor. */
    arm_clear_exclusive(env);
    uc->sys.reason = -1;
    uc->sys.entered = false;
    uc->cpu->stopped = false;
    err = uc_emu_start(uc, env->pc, 0, 0, 0);
    if (err) {
        return -(int)err;
    }
    *syndrome = uc->sys.syndrome;
    *vaddr = uc->sys.vaddr;
    *paddr = uc->sys.paddr;
    return uc->sys.reason < 0 ? -1000 : uc->sys.reason;
}

/* From any thread, while the engine is open. */
DEFAULT_VISIBILITY
void uc_arm64_sys_kick(uc_engine *uc, int preempt)
{
    if (preempt) {
        uc->sys.preempt = 1;
    } else {
        uc->sys.kick = 1;
    }
    smp_mb();
    cpu_exit(uc->cpu);
}

DEFAULT_VISIBILITY
void uc_arm64_sys_flush(uc_engine *uc, int instruction_cache)
{
    if (instruction_cache) {
        uc->sys.flush_tb = 1;
    } else {
        uc->sys.flush_tlb = 1;
    }
    smp_mb();
    cpu_exit(uc->cpu);
}

DEFAULT_VISIBILITY
void uc_arm64_sys_set_irq(uc_engine *uc, int level)
{
    if (level) {
        uc->cpu->interrupt_request |= CPU_INTERRUPT_HARD;
    } else {
        uc->cpu->interrupt_request &= ~CPU_INTERRUPT_HARD;
    }
}

DEFAULT_VISIBILITY
uint64_t uc_arm64_sys_pstate(uc_engine *uc)
{
    return pstate_read(SYS_ENV(uc));
}

DEFAULT_VISIBILITY
void uc_arm64_sys_set_pstate(uc_engine *uc, uint64_t value)
{
    CPUARMState *env = SYS_ENV(uc);

    aarch64_save_sp(env, arm_current_el(env));
    pstate_write(env, value);
    aarch64_restore_sp(env, arm_current_el(env));
    arm_rebuild_hflags(env);
}

DEFAULT_VISIBILITY
int uc_arm64_sys_read(uc_engine *uc, uint16_t encoding, uint64_t *value)
{
    CPUARMState *env = SYS_ENV(uc);
    const ARMCPRegInfo *ri;

    aarch64_save_sp(env, arm_current_el(env));
    switch (encoding) {
    case 0xc208: /* SP_EL0 */
        *value = env->sp_el[0];
        return 1;
    case 0xe208: /* SP_EL1 */
        *value = env->sp_el[1];
        return 1;
    case 0xc000: /* MIDR_EL1 */
        *value = env->cp15.vpidr_el2;
        return 1;
    case 0xc005: /* MPIDR_EL1 */
        *value = env->cp15.vmpidr_el2;
        return 1;
    }
    ri = sys_reginfo(env, encoding);
    if (!ri || (ri->type & ARM_CP_NO_RAW)) {
        return 0;
    }
    *value = read_raw_cp_reg(env, ri);
    return 1;
}

DEFAULT_VISIBILITY
int uc_arm64_sys_write(uc_engine *uc, uint16_t encoding, uint64_t value)
{
    CPUARMState *env = SYS_ENV(uc);
    const ARMCPRegInfo *ri;

    switch (encoding) {
    case 0xc208:
    case 0xe208:
        aarch64_save_sp(env, arm_current_el(env));
        env->sp_el[encoding >> 13 & 1] = value;
        aarch64_restore_sp(env, arm_current_el(env));
        return 1;
    case 0xc000:
        env->cp15.vpidr_el2 = value;
        return 1;
    case 0xc005:
        env->cp15.vmpidr_el2 = value;
        return 1;
    }
    ri = sys_reginfo(env, encoding);
    if (!ri || (ri->type & ARM_CP_NO_RAW)) {
        return 0;
    }
    if (ri->type & ARM_CP_CONST) {
        return 1; /* writes are ignored, as the guest's are */
    }
    if (ri->raw_writefn) {
        ri->raw_writefn(env, ri, value);
    } else if (ri->writefn) {
        ri->writefn(env, ri, value);
    } else if (cpreg_field_is_64bit(ri)) {
        CPREG_FIELD64(env, ri) = value;
    } else {
        CPREG_FIELD32(env, ri) = value;
    }
    sys_changed(env);
    return 1;
}

DEFAULT_VISIBILITY
void uc_arm64_sys_step(uc_engine *uc, int enable)
{
    if (uc->cpu->singlestep_enabled != (enable ? SSTEP_ENABLE : 0)) {
        uc->cpu->singlestep_enabled = enable ? SSTEP_ENABLE : 0;
        uc->tb_flush(uc);
    }
}

DEFAULT_VISIBILITY
void uc_arm64_sys_breakpoint(uc_engine *uc, uint64_t address, int insert)
{
    if (insert) {
        cpu_breakpoint_insert(uc->cpu, address, BP_GDB, NULL);
    } else {
        cpu_breakpoint_remove(uc->cpu, address, BP_GDB);
    }
}
