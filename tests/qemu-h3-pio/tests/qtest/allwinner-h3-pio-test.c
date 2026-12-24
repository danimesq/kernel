/*
 * Allwinner H3 PIO EINT tests.
 *
 * SPDX-License-Identifier: GPL-2.0-or-later
 */

#include "qemu/osdep.h"
#include "libqtest-single.h"

#define H3_MAIN_PIO_BASE  0x01c20800
#define H3_R_PIO_BASE     0x01f02c00
#define H3_R_INTC_BASE    0x01f00c00

#define PIO_PORT_STRIDE   0x24
#define PIO_IRQ_BASE      0x200
#define PIO_IRQ_STRIDE    0x20
#define PIO_IRQ_CTRL      0x10
#define PIO_IRQ_STATUS    0x14

#define PIN_EINT          0x6
#define IRQ_RISING        0
#define IRQ_FALLING       1
#define IRQ_LEVEL_HIGH    2
#define IRQ_LEVEL_LOW     3
#define IRQ_BOTH_EDGE     4

static uint32_t irq_cfg_addr(uint64_t base, unsigned int bank,
                             unsigned int pin)
{
    return base + PIO_IRQ_BASE + bank * PIO_IRQ_STRIDE + (pin / 8) * 4;
}

static uint32_t irq_ctrl_addr(uint64_t base, unsigned int bank)
{
    return base + PIO_IRQ_BASE + bank * PIO_IRQ_STRIDE + PIO_IRQ_CTRL;
}

static uint32_t irq_status_addr(uint64_t base, unsigned int bank)
{
    return base + PIO_IRQ_BASE + bank * PIO_IRQ_STRIDE + PIO_IRQ_STATUS;
}

static void set_pin_mux(QTestState *s, uint64_t base,
                        unsigned int port, unsigned int pin)
{
    uint32_t addr = base + port * PIO_PORT_STRIDE + (pin / 8) * 4;
    uint32_t shift = (pin % 8) * 4;
    uint32_t value = qtest_readl(s, addr);

    value = (value & ~(0xfu << shift)) | (PIN_EINT << shift);
    qtest_writel(s, addr, value);
}

static void set_irq_mode(QTestState *s, uint64_t base,
                         unsigned int bank, unsigned int pin,
                         unsigned int mode)
{
    uint32_t addr = irq_cfg_addr(base, bank, pin);
    uint32_t shift = (pin % 8) * 4;
    uint32_t value = qtest_readl(s, addr);

    value = (value & ~(0xfu << shift)) | (mode << shift);
    qtest_writel(s, addr, value);
}

static QTestState *h3_pio_test_init(void)
{
    QTestState *s = qtest_init("-machine orangepi-pc -m 1G");
    qtest_irq_intercept_in(s, "/machine/soc/gic");
    return s;
}

static void test_main_pio_multiple_pending_pins(void)
{
    QTestState *s = h3_pio_test_init();
    uint32_t mask = (1u << 0) | (1u << 5);

    set_pin_mux(s, H3_MAIN_PIO_BASE, 0, 0);
    set_pin_mux(s, H3_MAIN_PIO_BASE, 0, 5);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 0, 0, IRQ_RISING);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 0, 5, IRQ_RISING);
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 0, 0);
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 5, 0);
    qtest_writel(s, irq_ctrl_addr(H3_MAIN_PIO_BASE, 0), mask);

    /* Capture one edge, then inject a second pin before the first W1C ACK. */
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 0, 1);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 0);

    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 5, 1);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, mask);
    g_assert_true(qtest_get_irq(s, 11));

    /* W1C must remove only the selected source. */
    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 0);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 5);
    g_assert_true(qtest_get_irq(s, 11));

    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 5);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 0);
    g_assert_false(qtest_get_irq(s, 11));

    qtest_quit(s);
}

static void test_main_pio_two_parent_banks(void)
{
    QTestState *s = h3_pio_test_init();

    /* PA0 drives GIC SPI 11. */
    set_pin_mux(s, H3_MAIN_PIO_BASE, 0, 0);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 0, 0, IRQ_RISING);
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 0, 0);
    qtest_writel(s, irq_ctrl_addr(H3_MAIN_PIO_BASE, 0), 1u << 0);

    /* PG13 drives GIC SPI 17, using EINT bank 1 bit 13. */
    set_pin_mux(s, H3_MAIN_PIO_BASE, 6, 13);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 1, 13, IRQ_RISING);
    qtest_set_irq_in(s, "/machine/soc/pio", "PG", 13, 0);
    qtest_writel(s, irq_ctrl_addr(H3_MAIN_PIO_BASE, 1), 1u << 13);

    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 0, 1);
    qtest_set_irq_in(s, "/machine/soc/pio", "PG", 13, 1);

    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 0);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 1)),
                    ==, 1u << 13);
    g_assert_true(qtest_get_irq(s, 11));
    g_assert_true(qtest_get_irq(s, 17));

    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 0);
    g_assert_false(qtest_get_irq(s, 11));
    g_assert_true(qtest_get_irq(s, 17));

    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 1), 1u << 13);
    g_assert_false(qtest_get_irq(s, 17));

    qtest_quit(s);
}

static void test_main_pio_level_reasserts_after_w1c(void)
{
    QTestState *s = h3_pio_test_init();

    set_pin_mux(s, H3_MAIN_PIO_BASE, 0, 3);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 0, 3, IRQ_LEVEL_HIGH);
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 3, 0);
    qtest_writel(s, irq_ctrl_addr(H3_MAIN_PIO_BASE, 0), 1u << 3);

    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 3, 1);
    g_assert_true(qtest_get_irq(s, 11));
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 3);

    /* A still-active high level must reassert the W1C-cleared latch. */
    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 3);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 3);
    g_assert_true(qtest_get_irq(s, 11));

    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 3, 0);
    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 3);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 0);
    g_assert_false(qtest_get_irq(s, 11));

    qtest_quit(s);
}

static void test_main_pio_low_level_reasserts_after_w1c(void)
{
    QTestState *s = h3_pio_test_init();

    set_pin_mux(s, H3_MAIN_PIO_BASE, 0, 4);
    set_irq_mode(s, H3_MAIN_PIO_BASE, 0, 4, IRQ_LEVEL_LOW);
    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 4, 0);
    qtest_writel(s, irq_ctrl_addr(H3_MAIN_PIO_BASE, 0), 1u << 4);

    g_assert_true(qtest_get_irq(s, 11));
    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 4);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 1u << 4);
    g_assert_true(qtest_get_irq(s, 11));

    qtest_set_irq_in(s, "/machine/soc/pio", "PA", 4, 1);
    qtest_writel(s, irq_status_addr(H3_MAIN_PIO_BASE, 0), 1u << 4);
    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_MAIN_PIO_BASE, 0)),
                    ==, 0);
    g_assert_false(qtest_get_irq(s, 11));

    qtest_quit(s);
}

static void test_r_pio_pl11_to_gic_spi45(void)
{
    QTestState *s = h3_pio_test_init();

    set_pin_mux(s, H3_R_PIO_BASE, 0, 11);
    set_irq_mode(s, H3_R_PIO_BASE, 0, 11, IRQ_FALLING);
    qtest_set_irq_in(s, "/machine/soc/r_pio", "PL", 11, 1);
    qtest_writel(s, irq_ctrl_addr(H3_R_PIO_BASE, 0), 1u << 11);

    qtest_set_irq_in(s, "/machine/soc/r_pio", "PL", 11, 0);

    g_assert_cmphex(qtest_readl(s, irq_status_addr(H3_R_PIO_BASE, 0)),
                    ==, 1u << 11);
    g_assert_true(qtest_get_irq(s, 45));

    qtest_writel(s, irq_status_addr(H3_R_PIO_BASE, 0), 1u << 11);
    g_assert_false(qtest_get_irq(s, 45));

    qtest_quit(s);
}

static void test_r_intc_nmi_rising_edge_w1c(void)
{
    QTestState *s = h3_pio_test_init();
    qtest_writel(s, H3_R_INTC_BASE + 0x0c, 3);
    qtest_writel(s, H3_R_INTC_BASE + 0x40, 1);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 0);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 1);
    g_assert_true(qtest_get_irq(s, 32));
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 0);
    g_assert_false(qtest_get_irq(s, 32));
    qtest_quit(s);
}

static void test_r_intc_nmi_level_high_w1c(void)
{
    QTestState *s = h3_pio_test_init();
    qtest_writel(s, H3_R_INTC_BASE + 0x0c, 2);
    qtest_writel(s, H3_R_INTC_BASE + 0x40, 1);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 0);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 1);
    g_assert_true(qtest_get_irq(s, 32));
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 1);
    g_assert_true(qtest_get_irq(s, 32));
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 0);
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 0);
    g_assert_false(qtest_get_irq(s, 32));
    qtest_quit(s);
}

static void test_r_intc_nmi_level_low_w1c(void)
{
    QTestState *s = h3_pio_test_init();
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 1);
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1); /* discard reset rising edge */
    qtest_writel(s, H3_R_INTC_BASE + 0x0c, 0);
    qtest_writel(s, H3_R_INTC_BASE + 0x40, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 0);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 0);
    g_assert_true(qtest_get_irq(s, 32));
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 1);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 1);
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 0);
    g_assert_false(qtest_get_irq(s, 32));
    qtest_quit(s);
}

static void test_r_intc_nmi_falling_edge_w1c(void)
{
    QTestState *s = h3_pio_test_init();
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 1);
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1); /* discard reset rising edge */
    qtest_writel(s, H3_R_INTC_BASE + 0x0c, 1);
    qtest_writel(s, H3_R_INTC_BASE + 0x40, 1);
    qtest_set_irq_in(s, "/machine/soc/r_intc", "NMI", 0, 0);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 1);
    g_assert_true(qtest_get_irq(s, 32));
    qtest_writel(s, H3_R_INTC_BASE + 0x10, 1);
    g_assert_cmphex(qtest_readl(s, H3_R_INTC_BASE + 0x10), ==, 0);
    g_assert_false(qtest_get_irq(s, 32));
    qtest_quit(s);
}

int main(int argc, char **argv)
{
    g_test_init(&argc, &argv, NULL);

    qtest_add_func("/allwinner-h3/pio/main/multiple-pending",
                   test_main_pio_multiple_pending_pins);
    qtest_add_func("/allwinner-h3/pio/main/two-parent-banks",
                   test_main_pio_two_parent_banks);
    qtest_add_func("/allwinner-h3/pio/main/level-high-w1c",
                   test_main_pio_level_reasserts_after_w1c);
    qtest_add_func("/allwinner-h3/pio/main/level-low-w1c",
                   test_main_pio_low_level_reasserts_after_w1c);
    qtest_add_func("/allwinner-h3/pio/rtc/pl11-parent",
                   test_r_pio_pl11_to_gic_spi45);
    qtest_add_func("/allwinner-h3/r-intc/nmi/rising-edge-w1c",
                   test_r_intc_nmi_rising_edge_w1c);
    qtest_add_func("/allwinner-h3/r-intc/nmi/falling-edge-w1c",
                   test_r_intc_nmi_falling_edge_w1c);
    qtest_add_func("/allwinner-h3/r-intc/nmi/level-high-w1c",
                   test_r_intc_nmi_level_high_w1c);
    qtest_add_func("/allwinner-h3/r-intc/nmi/level-low-w1c",
                   test_r_intc_nmi_level_low_w1c);

    return g_test_run();
}
