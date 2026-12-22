//! What the emulated CPU cores have to get right between them, and at the
//! edge to the host: exclusives and atomics, broadcast maintenance, device
//! accesses, `WFI` and kicks. Hypervisor.framework has the CPU for these.
#![cfg(not(all(target_os = "macos", target_arch = "aarch64")))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use horizon_emu::{
    arm64::{DataAbort, SysReg, exception_class},
    cpu::{Exit, Vcpu, Vm, invalidate_instructions},
    memory::GuestRam,
};

const RAM_BASE: u64 = 0x8000_0000;
const RAM_SIZE: usize = 0x20_0000;
const SCTLR_MMU_OFF: u64 = 0x30D0_0800;
/// MMU and both caches on.
const SCTLR_MMU_ON: u64 = SCTLR_MMU_OFF | 0x1005;
/// 39-bit lower half, 4 KiB granule, walks cacheable, no upper half.
const TCR: u64 = 25 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23 | 2 << 32;
const EL1H_MASKED: u64 = 0x3C5;
const HVC64: u32 = 0x16;

fn hvc(immediate: u32) -> u32 {
    0xD400_0002 | immediate << 5
}

struct Guest {
    vm: Vm,
    // Dropped after the VM that maps it.
    ram: GuestRam,
}

impl Guest {
    fn new() -> Self {
        let ram = GuestRam::new(RAM_BASE, RAM_SIZE).unwrap();
        let vm = Vm::new().unwrap();
        // SAFETY: `ram` is page-aligned and outlives `vm`.
        unsafe { vm.map(ram.host_ptr(), ram.base(), ram.size()).unwrap() };
        Self { vm, ram }
    }

    fn code(&self, address: u64, code: &[u32]) -> u64 {
        let bytes: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.ram.write(address, &bytes).unwrap();
        invalidate_instructions(
            self.ram.host_ptr().wrapping_add((address - RAM_BASE) as usize),
            bytes.len(),
        );
        address
    }

    fn core(&self, pc: u64) -> Vcpu<'_> {
        let vcpu = Vcpu::new(&self.vm).unwrap();
        vcpu.set_sys_reg(SysReg::SCTLR_EL1, SCTLR_MMU_OFF).unwrap();
        vcpu.set_pstate(EL1H_MASKED).unwrap();
        vcpu.set_pc(pc).unwrap();
        vcpu
    }

    fn u64(&self, address: u64) -> u64 {
        self.ram.read_u64(address).unwrap()
    }

    fn set_u64(&self, address: u64, value: u64) {
        self.ram.write(address, &value.to_le_bytes()).unwrap();
    }

    /// Identity-maps RAM's gigabyte but for the 2 MiB at 0, whose first
    /// page maps `page`. Returns the tables' root and that page's descriptor.
    fn tables(&self, at: u64, page: u64) -> (u64, u64) {
        const NORMAL: u64 = 1 << 10 | 3 << 8;
        let (root, second, third) = (at, at + 0x1000, at + 0x2000);
        self.set_u64(root, second | 3);
        self.set_u64(root + 8 * (RAM_BASE >> 30), RAM_BASE | NORMAL | 1);
        self.set_u64(second, third | 3);
        self.set_u64(third, page | NORMAL | 3);
        (root, third)
    }

    fn mmu_on(&self, vcpu: &Vcpu, root: u64) {
        vcpu.set_sys_reg(SysReg::new(3, 0, 10, 2, 0), 0xFF).unwrap();
        vcpu.set_sys_reg(SysReg::TCR_EL1, TCR).unwrap();
        vcpu.set_sys_reg(SysReg::TTBR0_EL1, root).unwrap();
        vcpu.set_sys_reg(SysReg::SCTLR_EL1, SCTLR_MMU_ON).unwrap();
    }
}

/// Runs until an exit that is not another core's turn or a kick; its
/// syndrome and physical address.
fn exit(vcpu: &Vcpu) -> (u64, u64) {
    let started = Instant::now();
    loop {
        match vcpu.run().unwrap() {
            Exit::Canceled => assert!(
                started.elapsed() < Duration::from_secs(30),
                "the guest is stuck at {:#x}",
                vcpu.pc().unwrap()
            ),
            Exit::Exception {
                syndrome,
                physical_address,
                ..
            } => return (syndrome, physical_address),
            other => panic!("unexpected exit {other:?}"),
        }
    }
}

fn expect_hvc(vcpu: &Vcpu, immediate: u64) {
    let (syndrome, _) = exit(vcpu);
    assert_eq!(
        (exception_class(syndrome), syndrome & 0xFFFF),
        (HVC64, immediate),
        "at {:#x}",
        vcpu.pc().unwrap()
    );
}

#[test]
fn four_cores_increment_with_exclusives() {
    const ITERATIONS: u64 = 200_000;
    let guest = Guest::new();
    let counter = RAM_BASE + 0x1_0000;
    let entry = guest.code(
        RAM_BASE,
        &[
            0xC85F_FC02, // retry: LDAXR X2, [X0]
            0x9100_0442, // ADD X2, X2, #1
            0xC803_FC02, // STLXR W3, X2, [X0]
            0x35FF_FFA3, // CBNZ W3, retry
            0xF100_0421, // SUBS X1, X1, #1
            0x54FF_FF61, // B.NE retry
            hvc(0),
        ],
    );
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let core = guest.core(entry);
                core.set_gpr(0, counter).unwrap();
                core.set_gpr(1, ITERATIONS).unwrap();
                expect_hvc(&core, 0);
            });
        }
    });
    assert_eq!(guest.u64(counter), 4 * ITERATIONS);
}

/// One core spins on a flag that another sets: each gets its turns.
#[test]
fn a_spinning_core_does_not_starve_the_other() {
    let guest = Guest::new();
    let flag = RAM_BASE + 0x1_0000;
    let waits = guest.code(
        RAM_BASE,
        &[
            0xC8DF_FC01, // wait: LDAR X1, [X0]
            0xB4FF_FFE1, // CBZ X1, wait
            hvc(1),
        ],
    );
    let sets = guest.code(RAM_BASE + 0x1000, &[0xC89F_FC01, hvc(2)]); // STLR X1, [X0]
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let core = guest.core(waits);
            core.set_gpr(0, flag).unwrap();
            expect_hvc(&core, 1);
        });
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            let core = guest.core(sets);
            core.set_gpr(0, flag).unwrap();
            core.set_gpr(1, 1).unwrap();
            expect_hvc(&core, 2);
        });
    });
}

/// A core that has a translation cached sees the page move once another
/// core has invalidated it with a broadcast `TLBI`.
#[test]
fn a_broadcast_tlbi_reaches_the_other_core() {
    let guest = Guest::new();
    let (first, second) = (RAM_BASE + 0x2_0000, RAM_BASE + 0x3_0000);
    guest.set_u64(first, 0x1111);
    guest.set_u64(second, 0x2222);
    let (root, descriptor) = guest.tables(RAM_BASE + 0x1_0000, first);
    let reads = guest.code(
        RAM_BASE,
        &[0xF940_0001, hvc(1), 0xF940_0001, hvc(2)], // LDR X1, [X0]
    );
    let remaps = guest.code(
        RAM_BASE + 0x1000,
        &[
            0xF900_0001, // STR X1, [X0]
            0xD503_3B9F, // DSB ISH
            0xD508_8322, // TLBI VAE1IS, X2
            0xD503_3B9F, // DSB ISH
            0xD503_3FDF, // ISB
            hvc(3),
        ],
    );
    let reader = guest.core(reads);
    guest.mmu_on(&reader, root);
    reader.set_gpr(0, 0).unwrap();
    expect_hvc(&reader, 1);
    assert_eq!(reader.gpr(1).unwrap(), 0x1111);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            let core = guest.core(remaps);
            guest.mmu_on(&core, root);
            core.set_gpr(0, descriptor).unwrap();
            core.set_gpr(1, guest.u64(descriptor) - first + second)
                .unwrap();
            core.set_gpr(2, 0).unwrap();
            expect_hvc(&core, 3);
        });
    });
    expect_hvc(&reader, 2);
    assert_eq!(reader.gpr(1).unwrap(), 0x2222);
}

/// Code another core rewrote runs as rewritten after its `IC IVAU`, and
/// code a device or the host rewrote after the core's own.
#[test]
fn instruction_cache_maintenance_reaches_translated_code() {
    const MOV_X1_1: u32 = 0xD280_0021;
    const MOV_X1_2: u32 = 0xD280_0041;
    const MOV_X1_3: u32 = 0xD280_0061;
    let guest = Guest::new();
    let runs = guest.code(RAM_BASE, &[MOV_X1_1, hvc(1)]);
    let writes = guest.code(
        RAM_BASE + 0x1000,
        &[
            0xB900_0001, // STR W1, [X0]
            0xD50B_7B20, // DC CVAU, X0
            0xD503_3B9F, // DSB ISH
            0xD50B_7520, // IC IVAU, X0
            0xD503_3B9F, // DSB ISH
            0xD503_3FDF, // ISB
            hvc(2),
        ],
    );
    let runner = guest.core(runs);
    expect_hvc(&runner, 1);
    assert_eq!(runner.gpr(1).unwrap(), 1);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let core = guest.core(writes);
            core.set_gpr(0, runs).unwrap();
            core.set_gpr(1, MOV_X1_2.into()).unwrap();
            expect_hvc(&core, 2);
        });
    });
    runner.set_pc(runs).unwrap();
    expect_hvc(&runner, 1);
    assert_eq!(runner.gpr(1).unwrap(), 2);

    // Behind the engines' back, as a device's DMA does it.
    let after = guest.code(
        RAM_BASE + 0x2000,
        &[
            0xD508_751F, // IC IALLU
            0xD503_3B9F, // DSB ISH
            0xD503_3FDF, // ISB
            0xD61F_0000, // BR X0
        ],
    );
    guest.ram.write(runs, &MOV_X1_3.to_le_bytes()).unwrap();
    runner.set_pc(after).unwrap();
    runner.set_gpr(0, runs).unwrap();
    expect_hvc(&runner, 1);
    assert_eq!(runner.gpr(1).unwrap(), 3);
}

/// Loads and stores that leave memory say what they are, stop on their
/// instruction and change nothing.
#[test]
fn device_accesses_exit_with_their_syndrome() {
    const DEVICE: u64 = 0x7000_6040;
    let guest = Guest::new();
    // LDR W1; STRB W2; LDRSH X3; LDR X4 post-indexed, each through X0.
    for (code, is_write, transfer) in [
        (0xB940_0001u32, false, Some((4, 1))),
        (0x3900_0002, true, Some((1, 2))),
        (0x7980_0003, false, Some((2, 3))),
        (0xF840_8404, false, None),
    ] {
        let entry = guest.code(RAM_BASE, &[0xD503_201F, code]);
        let core = guest.core(entry);
        core.set_gpr(0, DEVICE).unwrap();
        for register in 1..=4 {
            core.set_gpr(register, 0xAAAA).unwrap();
        }
        let (syndrome, physical_address) = exit(&core);
        assert_eq!(exception_class(syndrome), exception_class::DATA_ABORT_LOWER);
        assert_eq!(physical_address, DEVICE);
        let abort = DataAbort::from_syndrome(syndrome);
        assert_eq!(abort.is_write, is_write, "{code:#x}");
        assert_eq!(
            abort.transfer.map(|transfer| (transfer.size, transfer.rt)),
            transfer,
            "{code:#x}"
        );
        assert_eq!(core.pc().unwrap(), entry + 4);
        assert_eq!(core.gpr(0).unwrap(), DEVICE);
        assert_eq!(core.gpr(4).unwrap(), 0xAAAA);
    }
}

#[test]
fn wfi_and_identification_and_trapped_registers() {
    let guest = Guest::new();
    let entry = guest.code(
        RAM_BASE,
        &[
            0xD538_0001, // MRS X1, MIDR_EL1
            0xD538_00A2, // MRS X2, MPIDR_EL1
            0xD503_207F, // WFI
            0xD53B_E023, // MRS X3, CNTPCT_EL0
            0xD518_F204, // MSR S3_0_C15_C2_0, X4
        ],
    );
    let core = guest.core(entry);
    core.set_sys_reg(SysReg::MIDR_EL1, 0x411F_D073).unwrap();
    core.set_sys_reg(SysReg::MPIDR_EL1, 0x8000_0002).unwrap();
    let (syndrome, _) = exit(&core);
    assert_eq!(exception_class(syndrome), exception_class::WFX);
    assert_eq!(syndrome & 1, 0);
    assert_eq!(core.pc().unwrap(), entry + 8);
    assert_eq!(core.gpr(1).unwrap(), 0x411F_D073);
    assert_eq!(core.gpr(2).unwrap(), 0x8000_0002);
    for (at, register, is_read, rt) in [
        (entry + 12, SysReg::CNTPCT_EL0, true, 3),
        (entry + 16, SysReg::new(3, 0, 15, 2, 0), false, 4),
    ] {
        core.set_pc(at).unwrap();
        let (syndrome, _) = exit(&core);
        assert_eq!(exception_class(syndrome), exception_class::SYSTEM_REGISTER);
        let access = horizon_emu::arm64::SysRegAccess::from_syndrome(syndrome);
        assert_eq!(
            (access.register, access.is_read, access.rt),
            (register, is_read, rt)
        );
        assert_eq!(core.pc().unwrap(), at);
    }
}

/// A SIMD instruction with `CPACR_EL1.FPEN` closed is taken to EL1, by which
/// kernels know whose registers to save; opened, it runs.
#[test]
fn simd_traps_while_it_is_disabled() {
    let guest = Guest::new();
    let vectors = RAM_BASE + 0x1000;
    guest.code(vectors + 0x200, &[hvc(9)]);
    let entry = guest.code(
        RAM_BASE,
        &[
            0x4F00_E420, // MOVI V0.16B, #1
            hvc(1),
            0xD518_1041, // MSR CPACR_EL1, X1
            0xD503_3FDF, // ISB
            0x4F00_E440, // MOVI V0.16B, #2
            hvc(2),
        ],
    );
    let core = guest.core(entry);
    core.set_sys_reg(SysReg::VBAR_EL1, vectors).unwrap();
    core.set_sys_reg(SysReg::new(3, 0, 1, 0, 2), 0).unwrap();
    core.set_gpr(1, 3 << 20).unwrap();
    expect_hvc(&core, 9);
    assert_eq!(core.sys_reg(SysReg::ESR_EL1).unwrap() >> 26, 0x07);
    assert_eq!(core.sys_reg(SysReg::ELR_EL1).unwrap(), entry);
    core.set_pstate(EL1H_MASKED).unwrap();
    core.set_pc(entry + 8).unwrap();
    expect_hvc(&core, 2);
}

/// Each ASID has its own translations of an address. They outlive a change of
/// ASID, as the CPU's do, until they are invalidated: by ASID, by address or
/// from another core, whichever ASID is in use then.
#[test]
fn translations_are_kept_by_asid_until_invalidated() {
    const NOT_GLOBAL: u64 = 1 << 11;
    let invalidations: [(u32, bool); 6] = [
        (0xD508_8747, false), // TLBI ASIDE1, X7
        (0xD508_8727, false), // TLBI VAE1, X7
        (0xD508_871F, false), // TLBI VMALLE1
        (0xD508_8347, true),  // TLBI ASIDE1IS, X7
        (0xD508_8327, true),  // TLBI VAE1IS, X7
        (0xD508_831F, true),  // TLBI VMALLE1IS
    ];
    for (tlbi, from_other_core) in invalidations {
        let guest = Guest::new();
        let page = |n: u64| RAM_BASE + 0x2_0000 + n * 0x1000;
        for n in 0..3 {
            guest.set_u64(page(n), 100 + n);
        }
        let (first, first_page) = guest.tables(RAM_BASE + 0x1_0000, page(0));
        let (second, second_page) = guest.tables(RAM_BASE + 0x1_4000, page(1));
        for descriptor in [first_page, second_page] {
            guest.set_u64(descriptor, guest.u64(descriptor) | NOT_GLOBAL);
        }
        let entry = guest.code(
            RAM_BASE,
            &[
                0xD518_2000, // MSR TTBR0_EL1, X0
                0xD503_3FDF, // ISB
                0xF940_0064, // LDR X4, [X3]
                0xD518_2001, // MSR TTBR0_EL1, X1
                0xD503_3FDF, // ISB
                0xF940_0065, // LDR X5, [X3]
                hvc(1),
            ],
        );
        let invalidate = guest.code(
            RAM_BASE + 0x100,
            &[
                tlbi,
                0xD503_3B9F, // DSB ISH
                0xD503_3FDF, // ISB
                hvc(2),
            ],
        );
        let core = guest.core(entry);
        guest.mmu_on(&core, second);
        core.set_gpr(0, first | 1 << 48).unwrap();
        core.set_gpr(1, second | 2 << 48).unwrap();
        core.set_gpr(3, 0).unwrap();
        core.set_gpr(7, 1 << 48).unwrap();
        let read = || {
            core.set_pc(entry).unwrap();
            expect_hvc(&core, 1);
            (core.gpr(4).unwrap(), core.gpr(5).unwrap())
        };
        assert_eq!(read(), (100, 101));
        assert_eq!(read(), (100, 101));
        guest.set_u64(first_page, guest.u64(first_page) + 2 * 0x1000);
        assert_eq!(read(), (100, 101), "{tlbi:#x}: not kept");
        // The first ASID is out of use now.
        if from_other_core {
            let other = guest.core(invalidate);
            guest.mmu_on(&other, second);
            other.set_gpr(7, 1 << 48).unwrap();
            expect_hvc(&other, 2);
        } else {
            core.set_pc(invalidate).unwrap();
            expect_hvc(&core, 2);
        }
        assert_eq!(read(), (102, 101), "{tlbi:#x}: still there");
    }
}

/// More ASIDs than the engine has places for still read their own pages.
#[test]
fn many_asids_do_not_mix() {
    const COUNT: u64 = 100;
    let guest = Guest::new();
    let entry = guest.code(
        RAM_BASE,
        &[
            0xD518_2000, // MSR TTBR0_EL1, X0
            0xD503_3FDF, // ISB
            0xF940_0064, // LDR X4, [X3]
            hvc(1),
        ],
    );
    // Each has the page of its own root at address 0, and a number at its end.
    let root = |n: u64| RAM_BASE + 0x2_0000 + n * 0x3000;
    for n in 0..COUNT {
        let (_, descriptor) = guest.tables(root(n), root(n));
        guest.set_u64(descriptor, guest.u64(descriptor) | 1 << 11);
        guest.set_u64(root(n) + 0xFF8, 1000 + n);
    }
    let core = guest.core(entry);
    guest.mmu_on(&core, root(0));
    core.set_gpr(3, 0xFF8).unwrap();
    // In turn, which never finds one, then among few, then far apart.
    let order = (0..2 * COUNT).chain((0..200).map(|n| n % 7)).chain((0..400).map(|n| n * 37));
    for n in order.map(|n| n % COUNT) {
        core.set_gpr(0, root(n) | (n + 1) << 48).unwrap();
        core.set_pc(entry).unwrap();
        expect_hvc(&core, 1);
        assert_eq!(core.gpr(4).unwrap(), 1000 + n);
    }
}

/// The virtual timer's registers hold what is written; arming it, which the
/// machine has no interrupt for, is reported.
#[test]
fn the_virtual_timer_is_the_cores_own() {
    let guest = Guest::new();
    let entry = guest.code(
        RAM_BASE,
        &[
            0xD51B_E341, // MSR CNTV_CVAL_EL0, X1
            0xD51B_E33F, // MSR CNTV_CTL_EL0, XZR
            0xD53B_E342, // MRS X2, CNTV_CVAL_EL0
            hvc(1),
            0xD51B_E323, // MSR CNTV_CTL_EL0, X3
            0x1400_0000, // B .
        ],
    );
    let core = guest.core(entry);
    core.set_gpr(1, u64::MAX).unwrap();
    core.set_gpr(3, 1).unwrap();
    expect_hvc(&core, 1);
    assert_eq!(core.gpr(2).unwrap(), u64::MAX);
    loop {
        match core.run().unwrap() {
            Exit::Canceled => {}
            Exit::VtimerActivated => break,
            other => panic!("unexpected exit {other:?}"),
        }
    }
}

/// A kick is seen however it falls between entries and exits.
#[test]
fn a_kick_is_never_lost() {
    let guest = Guest::new();
    let entry = guest.code(RAM_BASE, &[0x1400_0000]); // B .
    let core = guest.core(entry);
    let handle = core.handle();
    let (kicked, done) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                if !kicked.swap(true, Ordering::SeqCst) {
                    handle.kick().unwrap();
                }
                std::hint::spin_loop();
            }
        });
        for _ in 0..20_000 {
            // Nothing else ends this run: a lost kick hangs the test.
            assert!(matches!(core.run().unwrap(), Exit::Canceled));
            kicked.store(false, Ordering::SeqCst);
        }
        done.store(true, Ordering::SeqCst);
    });
}
