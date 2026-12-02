#include <tinydep/value.h>

#define UART0 ((volatile unsigned char *)0x10000000UL)
/* QEMU virt "sifive_test" device: writing to it ends the emulator. */
#define TEST_FINISHER ((volatile unsigned int *)0x00100000UL)
#define FINISHER_PASS 0x5555u
#define FINISHER_FAIL(code) (((unsigned int)(code) << 16) | 0x3333u)

static void uart_puts(const char *s) {
    while (*s) {
        *UART0 = (unsigned char)*s++;
    }
}

int main(void);

__attribute__((section(".text.entry"), naked, noreturn)) void _start(void) {
    __asm__ volatile(
        ".option push\n"
        ".option norelax\n"
        "la gp, __global_pointer$\n"
        ".option pop\n"
        "la sp, __stack_top\n"
        "call main\n"
        "1: wfi\n"
        "j 1b\n");
}

int main(void) {
    if (tinydep_value() == 42) {
        uart_puts("VALIDATION_OK\n");
        *TEST_FINISHER = FINISHER_PASS;
    } else {
        uart_puts("VALIDATION_BAD\n");
        *TEST_FINISHER = FINISHER_FAIL(1);
    }
    for (;;) {
        __asm__ volatile("wfi");
    }
}
