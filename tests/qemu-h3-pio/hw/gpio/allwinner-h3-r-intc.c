/*
 * Allwinner H3 RTC-domain interrupt controller (R_INTC) model.
 * Models the local latched external NMI and its level-high GIC output.
 * Other direct and muxed wakeup IRQ banks are outside this acceptance model.
 * SPDX-License-Identifier: GPL-2.0-or-later
 */
#include "qemu/osdep.h"
#include "hw/gpio/allwinner-h3-r-intc.h"
#include "hw/core/irq.h"
#include "hw/core/sysbus.h"
#include "migration/vmstate.h"
#include "qemu/log.h"
#include "qemu/module.h"

#define AW_H3_R_INTC_IOSIZE 0x100
#define NMI_CTRL 0x0c
#define PENDING0 0x10
#define ENABLE0 0x40
#define ENABLE1 0x44
#define NMI_BIT 1u

typedef struct AwH3RIntcState {
    SysBusDevice parent_obj;
    MemoryRegion iomem;
    qemu_irq irq;
    uint32_t nmi_ctrl, pending0, enable0, enable1;
    bool input_level;
} AwH3RIntcState;

static void update_irq(AwH3RIntcState *s)
{
    qemu_set_irq(s->irq, (s->pending0 & s->enable0 & NMI_BIT) != 0);
}

static void refresh_level(AwH3RIntcState *s)
{
    if ((s->nmi_ctrl == 0 && !s->input_level) ||
        (s->nmi_ctrl == 2 && s->input_level)) {
        s->pending0 |= NMI_BIT;
    }
    update_irq(s);
}

static void set_nmi(void *opaque, int line, int level)
{
    AwH3RIntcState *s = opaque;
    bool old = s->input_level, next = level != 0, triggered = false;
    (void)line;
    s->input_level = next;
    switch (s->nmi_ctrl) {
    case 0: triggered = !next; break;       /* level low */
    case 1: triggered = old && !next; break;/* falling */
    case 2: triggered = next; break;        /* level high */
    case 3: triggered = !old && next; break;/* rising */
    default: break;
    }
    if (triggered) s->pending0 |= NMI_BIT;
    refresh_level(s);
}

static uint64_t read_reg(void *opaque, hwaddr offset, unsigned int size)
{
    AwH3RIntcState *s = opaque;
    (void)size;
    switch (offset) {
    case NMI_CTRL: return s->nmi_ctrl;
    case PENDING0: return s->pending0;
    case ENABLE0: return s->enable0;
    case ENABLE1: return s->enable1;
    default:
        if (offset >= AW_H3_R_INTC_IOSIZE)
            qemu_log_mask(LOG_GUEST_ERROR, "allwinner-h3-r-intc: invalid read 0x%" HWADDR_PRIx "\\n", offset);
        return 0;
    }
}

static void write_reg(void *opaque, hwaddr offset, uint64_t value, unsigned int size)
{
    AwH3RIntcState *s = opaque;
    (void)size;
    switch (offset) {
    case NMI_CTRL:
        s->nmi_ctrl = value & 3;
        refresh_level(s);
        break;
    case PENDING0:
        s->pending0 &= ~((uint32_t)value & NMI_BIT); /* W1C */
        refresh_level(s);
        break;
    case ENABLE0:
        s->enable0 = value;
        update_irq(s);
        break;
    case ENABLE1:
        s->enable1 = value;
        break;
    default:
        if (offset >= AW_H3_R_INTC_IOSIZE)
            qemu_log_mask(LOG_GUEST_ERROR, "allwinner-h3-r-intc: invalid write 0x%" HWADDR_PRIx "\\n", offset);
        break;
    }
}

static const MemoryRegionOps ops = {
    .read = read_reg, .write = write_reg,
    .endianness = DEVICE_LITTLE_ENDIAN,
    .valid.min_access_size = 4, .valid.max_access_size = 4,
};

static const VMStateDescription vmstate = {
    .name = TYPE_AW_H3_R_INTC, .version_id = 1, .minimum_version_id = 1,
    .fields = (const VMStateField[]) {
        VMSTATE_UINT32(nmi_ctrl, AwH3RIntcState),
        VMSTATE_UINT32(pending0, AwH3RIntcState),
        VMSTATE_UINT32(enable0, AwH3RIntcState),
        VMSTATE_UINT32(enable1, AwH3RIntcState),
        VMSTATE_BOOL(input_level, AwH3RIntcState),
        VMSTATE_END_OF_LIST()
    }
};

static void reset(DeviceState *dev)
{
    AwH3RIntcState *s = (AwH3RIntcState *)dev;
    s->nmi_ctrl = 3; s->pending0 = 0; s->enable0 = 0;
    s->enable1 = 0; s->input_level = false;
    update_irq(s);
}

static void realize(DeviceState *dev, Error **errp)
{
    AwH3RIntcState *s = (AwH3RIntcState *)dev;
    (void)errp;
    memory_region_init_io(&s->iomem, OBJECT(s), &ops, s,
                          TYPE_AW_H3_R_INTC, AW_H3_R_INTC_IOSIZE);
    qdev_init_gpio_in_named(dev, set_nmi, "NMI", 1);
    sysbus_init_irq(SYS_BUS_DEVICE(dev), &s->irq);
    sysbus_init_mmio(SYS_BUS_DEVICE(dev), &s->iomem);
}

static void class_init(ObjectClass *klass, const void *data)
{
    DeviceClass *dc = DEVICE_CLASS(klass);
    dc->realize = realize;
    device_class_set_legacy_reset(dc, reset);
    dc->vmsd = &vmstate;
    dc->desc = "Allwinner H3 RTC interrupt controller";
}

static const TypeInfo info = {
    .name = TYPE_AW_H3_R_INTC, .parent = TYPE_SYS_BUS_DEVICE,
    .instance_size = sizeof(AwH3RIntcState), .class_init = class_init,
};

static void register_types(void) { type_register_static(&info); }
type_init(register_types)
