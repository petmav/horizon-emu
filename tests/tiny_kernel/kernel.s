// A kernel small enough to read, that asks of the machine what a real one
// does first: an identity map, vectors, the interrupt controller and each
// core's timer, the other cores through PSCI, atomics and interrupts between
// them, and the UART. `kernel.bin` is its `.text`; see `../tiny_kernel.rs`.
//
// Entered at EL1 with the MMU off, at 0x80060000. It prints "tiny kernel ok"
// when all four cores have done their part, "bad <letter>" at a fault.

.equ LOAD,      0x80060000
.equ CORES,     4
.equ TICKS,     5
.equ ROUNDS,    2000
.equ TICK,      19200           // 1 ms of the 19.2 MHz counter
.equ GICD,      0x50041000
.equ GICC,      0x50042000
.equ UART,      0x70006000
.equ CPU_ON,    0xC4000003
.equ CPU_OFF,   0x84000002

.text
.balign 4096
image:
    b       early

// The call of the loader, as the image decoder knows it.
early:
    adr     x0, image
    adr     x1, layout
    adr     x4, p_ini1
    ldr     x2, [x4]
    add     x2, x2, x4
    adr     x4, p_loader
    ldr     x3, [x4]
    add     x3, x3, x4
    blr     x3
    b       .

.balign 8
p_ini1:     .quad ini1 - p_ini1
p_loader:   .quad loader - p_loader
layout:
    .word image - layout, text_end - layout         // text
    .word text_end - layout, text_end - layout      // rodata
    .word data - layout, data_end - layout          // data
    .word data_end - layout, data_end - layout      // bss
    .word image_end - layout                        // end
    .word data - layout                             // dynamic
    .word data - layout, data - layout              // constructors
    .word data - layout                             // translation registers
ini1:       .quad 0

// Core 0. X19 is the core's number, X20 the shared data.
loader:
    mov     x19, #0
    // Two gigabyte blocks: devices at 0x40000000, memory at 0x80000000.
    adr     x0, tables
    ldr     x1, =0x40000000 | 1 << 54 | 1 << 53 | 1 << 10 | 0 << 2 | 1
    str     x1, [x0, #8]
    ldr     x1, =0x80000000 | 1 << 10 | 3 << 8 | 1 << 2 | 1
    str     x1, [x0, #16]
    dsb     ish
    bl      core_setup

    // The distributor, then the others.
    ldr     x1, =GICD
    ldr     w0, [x1]
    orr     w0, w0, #1
    str     w0, [x1]
    mov     x21, #1
1:  ldr     x0, =CPU_ON
    mov     x1, x21
    adr     x2, secondary
    mov     x3, x21
    smc     #1
    cbnz    x0, bad_smc
    add     x21, x21, #1
    cmp     x21, #CORES
    b.ne    1b

    bl      work
    // Each of the others interrupts this core when it is done.
2:  wfi
    ldr     w0, [x20, #sgis - data]
    cmp     w0, #CORES - 1
    b.ne    2b
    ldr     x0, [x20, #counter - data]
    ldr     x1, =CORES * ROUNDS
    cmp     x0, x1
    b.ne    bad_count
    msr     daifset, #2
    adr     x0, text_ok
    bl      print
    b       .

secondary:
    mov     x19, x0
    bl      core_setup
    bl      work
    // SGI 1 to core 0.
    dsb     ish
    ldr     x1, =GICD + 0xF00
    ldr     w0, =1 << 16 | 1 << 15 | 1
    str     w0, [x1]
    msr     daifset, #2
    ldr     x0, =CPU_OFF
    smc     #1
    b       bad_smc

// MMU, vectors, stack, interrupt controller interface.
core_setup:
    adr     x20, data
    adr     x0, stacks
    add     x1, x19, #1
    add     x0, x0, x1, lsl #10
    msr     spsel, #1
    mov     sp, x0
    adr     x0, vectors
    msr     vbar_el1, x0
    ldr     x0, =0xFF00             // 0: Device-nGnRnE, 1: Normal write-back
    msr     mair_el1, x0
    // 39-bit lower half, 4 KiB granule, no upper half, 36-bit PA.
    ldr     x0, =25 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23 | 1 << 32
    msr     tcr_el1, x0
    adr     x0, tables
    msr     ttbr0_el1, x0
    isb
    tlbi    vmalle1
    dsb     nsh
    isb
    mrs     x0, sctlr_el1
    mov     x1, #0x1005             // M, C, I
    orr     x0, x0, x1
    msr     sctlr_el1, x0
    isb
    ldr     x1, =GICD
    ldr     w0, =1 << 30 | 1 << 1   // the timer's PPI, SGI 1
    str     w0, [x1, #0x100]
    ldr     x1, =GICC
    mov     w0, #0xFF
    str     w0, [x1, #4]
    mov     w0, #1
    str     w0, [x1]
    ret

// Waits TICKS timer interrupts in WFI, then counts with the others.
work:
    mrs     x0, cntpct_el0
    ldr     x1, =TICK
    add     x0, x0, x1
    msr     cntp_cval_el0, x0
    mov     x0, #1
    msr     cntp_ctl_el0, x0
    isb
    msr     daifclr, #2
    add     x2, x20, #ticks - data
1:  wfi
    ldr     w0, [x2, x19, lsl #2]
    cmp     w0, #TICKS
    b.lo    1b
    add     x2, x20, #counter - data
    ldr     x3, =ROUNDS
2:  ldaxr   x0, [x2]
    add     x0, x0, #1
    stlxr   w1, x0, [x2]
    cbnz    w1, 2b
    subs    x3, x3, #1
    b.ne    2b
    ret

irq:
    stp     x0, x1, [sp, #-32]!
    stp     x2, x3, [sp, #16]
    ldr     x1, =GICC
    ldr     w0, [x1, #0xC]          // acknowledge
    and     w2, w0, #0x3FF
    cmp     w2, #30
    b.eq    1f
    cmp     w2, #1
    b.ne    bad_irq
    // Only core 0 is sent these, so the count needs no exclusive.
    ldr     w3, [x20, #sgis - data]
    add     w3, w3, #1
    str     w3, [x20, #sgis - data]
    b       3f
1:  add     x3, x20, #ticks - data
    add     x3, x3, x19, lsl #2
    ldr     w2, [x3]
    add     w2, w2, #1
    str     w2, [x3]
    cmp     w2, #TICKS
    b.lo    2f
    msr     cntp_ctl_el0, xzr       // enough
    b       3f
2:  mrs     x2, cntp_cval_el0
    ldr     x3, =TICK
    add     x2, x2, x3
    msr     cntp_cval_el0, x2
3:  isb
    str     w0, [x1, #0x10]         // end of interrupt
    dsb     sy
    ldp     x2, x3, [sp, #16]
    ldp     x0, x1, [sp], #32
    eret

bad_smc:    mov w9, #'s'
            b   bad
bad_count:  mov w9, #'c'
            b   bad
bad_irq:    mov w9, #'i'
            b   bad
bad_vector: mov w9, #'v'
bad:
    msr     daifset, #2
    adr     x0, text_bad
    bl      print
    ldr     x1, =UART
    str     w9, [x1]
    mov     w9, #'\n'
    str     w9, [x1]
    b       .

print:
    ldr     x1, =UART
1:  ldr     w2, [x1, #0x14]
    tbnz    w2, #8, 1b              // the transmit FIFO is full
    ldrb    w2, [x0], #1
    cbz     w2, 2f
    str     w2, [x1]
    b       1b
2:  ret

text_ok:    .asciz "tiny kernel ok\n"
text_bad:   .asciz "bad "
.balign 8
.ltorg

.balign 2048
vectors:
.rept 5
    b       bad_vector
    .balign 128
.endr
    b       irq                     // IRQ, current EL with SP_ELx
    .balign 128
.rept 10
    b       bad_vector
    .balign 128
.endr

.balign 4096
text_end:
data:
counter:    .quad 0
sgis:       .word 0
.balign 16
ticks:      .word 0, 0, 0, 0
.balign 4096
stacks:     .space 4096
tables:     .space 4096
data_end:
image_end:
