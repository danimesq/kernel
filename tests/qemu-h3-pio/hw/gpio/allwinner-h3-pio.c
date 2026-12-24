/*
 * Allwinner H3 PIO pin controller model.
 *
 * This model covers the H3 main PIO EINT banks (PA and PG) and the RTC
 * PIO EINT bank (PL). It intentionally models the input and interrupt
 * path needed by EINT users rather than every pinmux peripheral.
 *
 * SPDX-License-Identifier: GPL-2.0-or-later
 */

#include "qemu/osdep.h"
#include "hw/gpio/allwinner-h3-pio.h"
#include "hw/core/irq.h"
#include "hw/core/qdev-properties.h"
#include "hw/core/sysbus.h"
#include "migration/vmstate.h"
#include "qemu/log.h"
#include "qemu/module.h"

#define AW_H3_PIO_IOSIZE             0x400
#define AW_H3_PIO_REGS_NUM           (AW_H3_PIO_IOSIZE / sizeof(uint32_t))
#define AW_H3_PIO_PORT_STRIDE        0x24
#define AW_H3_PIO_DAT_OFFSET         0x10
#define AW_H3_PIO_IRQ_CFG_BASE       0x200
#define AW_H3_PIO_IRQ_BANK_STRIDE    0x20
#define AW_H3_PIO_IRQ_CTRL_OFFSET    0x10
#define AW_H3_PIO_IRQ_STATUS_OFFSET  0x14
#define AW_H3_PIO_MUX_EINT           0x6

typedef struct AwH3PioState {
    SysBusDevice parent_obj;

    MemoryRegion iomem;
    qemu_irq irq[2];

    uint32_t regs[AW_H3_PIO_REGS_NUM];
    bool rtc;
    bool inject_pa5_on_w1c;
} AwH3PioState;

static unsigned int aw_h3_pio_bank_count(const AwH3PioState *s)
{
    return s->rtc ? 1 : 2;
}

static uint32_t aw_h3_pio_valid_mask(const AwH3PioState *s,
                                     unsigned int bank)
{
    if (s->rtc) {
        return bank == 0 ? 0x00000fff : 0;
    }

    switch (bank) {
    case 0:
        return 0x003fffff; /* PA0..PA21 */
    case 1:
        return 0x00003fff; /* PG0..PG13 */
    default:
        return 0;
    }
}

static unsigned int aw_h3_pio_port_for_bank(const AwH3PioState *s,
                                            unsigned int bank)
{
    if (s->rtc) {
        return 0; /* PL */
    }

    return bank == 0 ? 0 : 6; /* PA, PG */
}

static uint32_t aw_h3_pio_irq_reg(unsigned int bank, unsigned int offset)
{
    return AW_H3_PIO_IRQ_CFG_BASE +
           bank * AW_H3_PIO_IRQ_BANK_STRIDE + offset;
}

static bool aw_h3_pio_pin_is_eint(const AwH3PioState *s,
                                  unsigned int port, unsigned int pin)
{
    unsigned int cfg_reg = port * AW_H3_PIO_PORT_STRIDE +
                           (pin / 8) * sizeof(uint32_t);
    unsigned int shift = (pin % 8) * 4;
    uint32_t mux = (s->regs[cfg_reg / 4] >> shift) & 0xf;

    return mux == AW_H3_PIO_MUX_EINT;
}

static unsigned int aw_h3_pio_irq_mode(const AwH3PioState *s,
                                       unsigned int bank, unsigned int pin)
{
    uint32_t cfg_reg = aw_h3_pio_irq_reg(bank, (pin / 8) * 4);
    unsigned int shift = (pin % 8) * 4;

    return (s->regs[cfg_reg / 4] >> shift) & 0xf;
}

static void aw_h3_pio_update_irqs(AwH3PioState *s)
{
    unsigned int bank;

    for (bank = 0; bank < aw_h3_pio_bank_count(s); bank++) {
        uint32_t control = s->regs[
            aw_h3_pio_irq_reg(bank, AW_H3_PIO_IRQ_CTRL_OFFSET) / 4];
        uint32_t status = s->regs[
            aw_h3_pio_irq_reg(bank, AW_H3_PIO_IRQ_STATUS_OFFSET) / 4];
        uint32_t pending = control & status &
                           aw_h3_pio_valid_mask(s, bank);

        qemu_set_irq(s->irq[bank], pending != 0);
    }
}

/*
 * A level interrupt remains pending while the configured active level is
 * present. Re-evaluate it after a W1C write, mux change, or input change.
 */
static void aw_h3_pio_refresh_level_sources(AwH3PioState *s)
{
    unsigned int bank;

    for (bank = 0; bank < aw_h3_pio_bank_count(s); bank++) {
        unsigned int port = aw_h3_pio_port_for_bank(s, bank);
        uint32_t valid = aw_h3_pio_valid_mask(s, bank);
        uint32_t *status = &s->regs[
            aw_h3_pio_irq_reg(bank, AW_H3_PIO_IRQ_STATUS_OFFSET) / 4];
        uint32_t dat = s->regs[
            (port * AW_H3_PIO_PORT_STRIDE + AW_H3_PIO_DAT_OFFSET) / 4];
        unsigned int pin;

        for (pin = 0; pin < 32; pin++) {
            uint32_t bit = 1u << pin;
            bool high;
            unsigned int mode;

            if (!(valid & bit) ||
                !aw_h3_pio_pin_is_eint(s, port, pin)) {
                continue;
            }

            mode = aw_h3_pio_irq_mode(s, bank, pin);
            high = (dat & bit) != 0;

            if ((mode == 2 && high) || (mode == 3 && !high)) {
                *status |= bit;
            }
        }
    }

    aw_h3_pio_update_irqs(s);
}

static void aw_h3_pio_set_input(AwH3PioState *s, unsigned int port,
                                unsigned int bank, int pin, int level)
{
    unsigned int dat_reg = (port * AW_H3_PIO_PORT_STRIDE +
                            AW_H3_PIO_DAT_OFFSET) / 4;
    uint32_t bit = 1u << pin;
    uint32_t dat = s->regs[dat_reg];
    bool old_level = (dat & bit) != 0;
    bool new_level = level != 0;

    if (new_level) {
        dat |= bit;
    } else {
        dat &= ~bit;
    }
    s->regs[dat_reg] = dat;

    if (aw_h3_pio_pin_is_eint(s, port, pin)) {
        unsigned int mode = aw_h3_pio_irq_mode(s, bank, pin);
        bool triggered = false;

        switch (mode) {
        case 0: /* Rising edge */
            triggered = !old_level && new_level;
            break;
        case 1: /* Falling edge */
            triggered = old_level && !new_level;
            break;
        case 2: /* High level */
            triggered = new_level;
            break;
        case 3: /* Low level */
            triggered = !new_level;
            break;
        case 4: /* Both edges */
            triggered = old_level != new_level;
            break;
        default:
            break;
        }

        if (triggered) {
            uint32_t status_reg =
                aw_h3_pio_irq_reg(bank, AW_H3_PIO_IRQ_STATUS_OFFSET) / 4;
            s->regs[status_reg] |= bit;
        }
    }

    aw_h3_pio_refresh_level_sources(s);
}

static void aw_h3_pio_set_pa(void *opaque, int pin, int level)
{
    AwH3PioState *s = opaque;

    if (!s->rtc && pin >= 0 && pin < 22) {
        aw_h3_pio_set_input(s, 0, 0, pin, level);
    }
}

static void aw_h3_pio_set_pg(void *opaque, int pin, int level)
{
    AwH3PioState *s = opaque;

    if (!s->rtc && pin >= 0 && pin < 14) {
        aw_h3_pio_set_input(s, 6, 1, pin, level);
    }
}

static void aw_h3_pio_set_pl(void *opaque, int pin, int level)
{
    AwH3PioState *s = opaque;

    if (s->rtc && pin >= 0 && pin < 12) {
        aw_h3_pio_set_input(s, 0, 0, pin, level);
    }
}

static uint64_t aw_h3_pio_read(void *opaque, hwaddr offset,
                               unsigned int size)
{
    AwH3PioState *s = opaque;

    (void)size;

    if (offset >= AW_H3_PIO_IOSIZE) {
        qemu_log_mask(LOG_GUEST_ERROR,
                      "allwinner-h3-pio: read outside register window: 0x%"
                      HWADDR_PRIx "\n", offset);
        return 0;
    }

    return s->regs[offset / sizeof(uint32_t)];
}

static void aw_h3_pio_write(void *opaque, hwaddr offset, uint64_t value,
                            unsigned int size)
{
    AwH3PioState *s = opaque;
    unsigned int bank = 0;
    unsigned int bank_offset = 0;

    (void)size;

    if (offset >= AW_H3_PIO_IOSIZE) {
        qemu_log_mask(LOG_GUEST_ERROR,
                      "allwinner-h3-pio: write outside register window: 0x%"
                      HWADDR_PRIx "\n", offset);
        return;
    }

    if (offset >= AW_H3_PIO_IRQ_CFG_BASE) {
        bank = (offset - AW_H3_PIO_IRQ_CFG_BASE) /
               AW_H3_PIO_IRQ_BANK_STRIDE;
        bank_offset = (offset - AW_H3_PIO_IRQ_CFG_BASE) %
                      AW_H3_PIO_IRQ_BANK_STRIDE;

        if (bank < aw_h3_pio_bank_count(s) &&
            bank_offset == AW_H3_PIO_IRQ_STATUS_OFFSET) {
            /* Interrupt status is write-one-to-clear. */
            s->regs[offset / 4] &= ~(uint32_t)value;

            /*
             * Deterministic race injection for the live-kernel acceptance
             * test: raise PA5 after the guest has snapshotted PA0 but while
             * its W1C transaction for PA0 is still being acknowledged.
             * Require PA5 to be muxed as EINT with rising-edge mode first:
             * the kernel also W1C-clears PA0 during irq_init(), before this
             * test pin is configured, and that initialization must not spend
             * the one-shot hook.
             * The new bit must survive and be found by the next scan pass.
             */
            if (!s->rtc && s->inject_pa5_on_w1c && bank == 0 &&
                ((uint32_t)value & (1u << 0)) &&
                aw_h3_pio_pin_is_eint(s, 0, 5) &&
                aw_h3_pio_irq_mode(s, 0, 5) == 0) {
                s->inject_pa5_on_w1c = false;
                aw_h3_pio_set_input(s, 0, 0, 5, 0);
                aw_h3_pio_set_input(s, 0, 0, 5, 1);
            }

            aw_h3_pio_refresh_level_sources(s);
            return;
        }
    }

    s->regs[offset / sizeof(uint32_t)] = value;

    if (offset < AW_H3_PIO_IRQ_CFG_BASE) {
        /* Pin mux writes can activate an already asserted level source. */
        aw_h3_pio_refresh_level_sources(s);
        return;
    }

    if (bank < aw_h3_pio_bank_count(s) &&
        (bank_offset == AW_H3_PIO_IRQ_CTRL_OFFSET ||
         bank_offset <= 0x0c)) {
        aw_h3_pio_refresh_level_sources(s);
        return;
    }

    aw_h3_pio_update_irqs(s);
}

static const MemoryRegionOps aw_h3_pio_ops = {
    .read = aw_h3_pio_read,
    .write = aw_h3_pio_write,
    .endianness = DEVICE_LITTLE_ENDIAN,
    .valid.min_access_size = 4,
    .valid.max_access_size = 4,
};

static const VMStateDescription vmstate_aw_h3_pio = {
    .name = TYPE_AW_H3_PIO,
    .version_id = 1,
    .minimum_version_id = 1,
    .fields = (const VMStateField[]) {
        VMSTATE_UINT32_ARRAY(regs, AwH3PioState, AW_H3_PIO_REGS_NUM),
        VMSTATE_BOOL(inject_pa5_on_w1c, AwH3PioState),
        VMSTATE_END_OF_LIST()
    }
};

static void aw_h3_pio_reset(DeviceState *dev)
{
    AwH3PioState *s = (AwH3PioState *)dev;

    memset(s->regs, 0, sizeof(s->regs));
    aw_h3_pio_update_irqs(s);
}

static void aw_h3_pio_realize(DeviceState *dev, Error **errp)
{
    AwH3PioState *s = (AwH3PioState *)dev;

    (void)errp;

    memory_region_init_io(&s->iomem, OBJECT(s), &aw_h3_pio_ops, s,
                          TYPE_AW_H3_PIO, AW_H3_PIO_IOSIZE);

    if (s->rtc) {
        qdev_init_gpio_in_named(dev, aw_h3_pio_set_pl, "PL", 12);
    } else {
        qdev_init_gpio_in_named(dev, aw_h3_pio_set_pa, "PA", 22);
        qdev_init_gpio_in_named(dev, aw_h3_pio_set_pg, "PG", 14);
    }

    sysbus_init_irq(SYS_BUS_DEVICE(dev), &s->irq[0]);
    sysbus_init_irq(SYS_BUS_DEVICE(dev), &s->irq[1]);
    sysbus_init_mmio(SYS_BUS_DEVICE(dev), &s->iomem);
}

static const Property aw_h3_pio_properties[] = {
    DEFINE_PROP_BOOL("rtc", AwH3PioState, rtc, false),
    DEFINE_PROP_BOOL("inject-pa5-on-w1c", AwH3PioState,
                     inject_pa5_on_w1c, false),
};

static void aw_h3_pio_class_init(ObjectClass *klass, const void *data)
{
    DeviceClass *dc = DEVICE_CLASS(klass);

    dc->realize = aw_h3_pio_realize;
    device_class_set_legacy_reset(dc, aw_h3_pio_reset);
    dc->vmsd = &vmstate_aw_h3_pio;
    dc->desc = "Allwinner H3 PIO controller";
    device_class_set_props(dc, aw_h3_pio_properties);
}

static const TypeInfo aw_h3_pio_info = {
    .name = TYPE_AW_H3_PIO,
    .parent = TYPE_SYS_BUS_DEVICE,
    .instance_size = sizeof(AwH3PioState),
    .class_init = aw_h3_pio_class_init,
};

static void aw_h3_pio_register_types(void)
{
    type_register_static(&aw_h3_pio_info);
}

type_init(aw_h3_pio_register_types)
