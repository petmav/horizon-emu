//! The whole machine under a kernel of a page: all four cores, their
//! interrupts and timers, the high-level emulated secure monitor and the
//! UART, without any of the console's firmware.
//!
//! `tiny_kernel/kernel.bin` is the `.text` of `tiny_kernel/kernel.s`,
//! assembled for AArch64 by any assembler of GNU syntax:
//!
//! ```text
//! clang --target=aarch64-none-elf -c kernel.s -o kernel.o
//! llvm-objcopy -O binary -j .text kernel.o kernel.bin
//! ```

use std::{
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use horizon_emu::{
    boot::BootParams,
    image::KernelImage,
    keys::KeySet,
    machine::{Firmware, Machine, PacingEnd, RunEnd, RunOptions},
};

const LOAD_ADDRESS: u64 = 0x8006_0000;

/// Keeps what the guest prints, and stops the machine at the end of a line.
#[derive(Clone, Default)]
struct Console {
    text: Arc<Mutex<Vec<u8>>>,
    line: Arc<AtomicBool>,
}

impl Write for Console {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.text.lock().unwrap().extend_from_slice(bytes);
        if bytes.contains(&b'\n') {
            self.line.store(true, Ordering::SeqCst);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_tiny_kernel_brings_up_four_cores() {
    let image = include_bytes!("tiny_kernel/kernel.bin").to_vec();
    let kernel = KernelImage::from_flat(LOAD_ADDRESS, image).unwrap();
    // By way of the ELF form, as `extract-kernel` leaves kernels.
    let kernel = KernelImage::from_elf(&kernel.to_elf()).unwrap();
    let console = Console::default();
    let machine = Machine::new(
        Firmware::Kernel(kernel),
        &BootParams::default(),
        KeySet::default(),
        None,
        None,
        None,
        Box::new(console.clone()),
    )
    .unwrap();
    let report = machine.run(RunOptions {
        timeout: Some(Duration::from_secs(30)),
        stop: &console.line,
        trace_smc: false,
        trace_svc: false,
        buffer_bytes: 0,
        trace_devices: false,
        survey: false,
        cpu_slowdown: 1,
        cpu_slowdown_until: PacingEnd::Never,
        breakpoints: &[],
        tracepoints: &[],
        pokes: &[],
        steps_after_breakpoint: 0,
        list_threads: false,
        accept_forged_tickets: false,
        game_card_anchors: None,
        trace: &|_| {},
    });
    let text = String::from_utf8_lossy(&console.text.lock().unwrap()).into_owned();
    assert_eq!(text, "tiny kernel ok\n", "{report:#?}");
    assert!(matches!(report.ended, RunEnd::Requested), "{report:#?}");
    assert_eq!(report.smc_counts.get("CpuOn"), Some(&3));
    assert_eq!(report.smc_counts.get("CpuOff"), Some(&3));
}
