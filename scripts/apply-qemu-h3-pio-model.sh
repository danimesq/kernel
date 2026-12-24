#!/usr/bin/env bash
#
# Apply the tracked H3 PIO model and QTest fixture to an upstream QEMU checkout.
#
set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
QEMU_SRC="${1:-}"

if [[ -z "$QEMU_SRC" || ! -f "$QEMU_SRC/configure" ]]; then
    printf 'Usage: %s /path/to/qemu-source\n' "$0" >&2
    exit 2
fi

QEMU_SRC="$(cd -- "$QEMU_SRC" && pwd)"

install -D "$ROOT_DIR/tests/qemu-h3-pio/hw/gpio/allwinner-h3-pio.c" \
    "$QEMU_SRC/hw/gpio/allwinner-h3-pio.c"
install -D "$ROOT_DIR/tests/qemu-h3-pio/include/hw/gpio/allwinner-h3-pio.h" \
    "$QEMU_SRC/include/hw/gpio/allwinner-h3-pio.h"
install -D "$ROOT_DIR/tests/qemu-h3-pio/hw/gpio/allwinner-h3-r-intc.c" \
    "$QEMU_SRC/hw/gpio/allwinner-h3-r-intc.c"
install -D "$ROOT_DIR/tests/qemu-h3-pio/include/hw/gpio/allwinner-h3-r-intc.h" \
    "$QEMU_SRC/include/hw/gpio/allwinner-h3-r-intc.h"
install -D "$ROOT_DIR/tests/qemu-h3-pio/tests/qtest/allwinner-h3-pio-test.c" \
    "$QEMU_SRC/tests/qtest/allwinner-h3-pio-test.c"

python3 - "$QEMU_SRC" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])


def replace_once(path: str, old: str, new: str) -> None:
    file_path = root / path
    source = file_path.read_text()
    count = source.count(old)
    if count != 1:
        raise SystemExit(
            f"{path}: expected one patch anchor, found {count}: {old!r}"
        )
    file_path.write_text(source.replace(old, new, 1))


replace_once(
    "hw/gpio/Kconfig",
    "config ALLWINNER_GPIO\n    bool\n",
    "config ALLWINNER_GPIO\n    bool\n\n"
    "config ALLWINNER_H3_PIO\n    bool\n\n"
    "config ALLWINNER_H3_R_INTC\n    bool\n",
)

replace_once(
    "hw/gpio/meson.build",
    "system_ss.add(when: 'CONFIG_ALLWINNER_GPIO', "
    "if_true: files('allwinner-gpio.c'))\n",
    "system_ss.add(when: 'CONFIG_ALLWINNER_GPIO', "
    "if_true: files('allwinner-gpio.c'))\n"
    "system_ss.add(when: 'CONFIG_ALLWINNER_H3_PIO', "
    "if_true: files('allwinner-h3-pio.c'))\n"
    "system_ss.add(when: 'CONFIG_ALLWINNER_H3_R_INTC', "
    "if_true: files('allwinner-h3-r-intc.c'))\n",
)

arm_kconfig = root / "hw/arm/Kconfig"
source = arm_kconfig.read_text()
start = source.index("config ALLWINNER_H3\n")
end = source.find("\nconfig ", start + len("config ALLWINNER_H3\n"))
if end < 0:
    raise SystemExit("hw/arm/Kconfig: could not locate end of ALLWINNER_H3 block")
block = source[start:end]
anchor = "    select ALLWINNER_A10_PIT\n"
if block.count(anchor) != 1:
    raise SystemExit("hw/arm/Kconfig: expected one ALLWINNER_A10_PIT selector")
block = block.replace(
    anchor,
    anchor + "    select ALLWINNER_H3_PIO\n"
    "    select ALLWINNER_H3_R_INTC\n",
    1,
)
arm_kconfig.write_text(source[:start] + block + source[end:])

replace_once(
    "include/hw/arm/allwinner-h3.h",
    "    GICState gic;\n",
    "    GICState gic;\n"
    "    DeviceState *pio;\n"
    "    DeviceState *r_pio;\n"
    "    DeviceState *r_intc;\n",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    '#include "hw/arm/allwinner-h3.h"\n',
    '#include "hw/arm/allwinner-h3.h"\n'
    '#include "hw/gpio/allwinner-h3-pio.h"\n'
    '#include "hw/gpio/allwinner-h3-r-intc.h"\n',
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    { \"pio\",       0x01c20800, 1 * KiB },\n",
    "",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    { \"r_pio\",     0x01f02c00, 1 * KiB },\n",
    "",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    { \"r_intc\",    0x01f00c00, 1 * KiB },\n",
    "",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    AW_H3_GIC_SPI_TWI2      =  8,\n",
    "    AW_H3_GIC_SPI_TWI2      =  8,\n"
    "    AW_H3_GIC_SPI_PIO_PA    = 11,\n"
    "    AW_H3_GIC_SPI_PIO_PG    = 17,\n"
    "    AW_H3_GIC_SPI_R_PIO     = 45,\n"
    "    AW_H3_GIC_SPI_R_INTC_NMI = 32,\n",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    object_initialize_child(obj, \"gic\", &s->gic, TYPE_ARM_GIC);\n",
    "    object_initialize_child(obj, \"gic\", &s->gic, TYPE_ARM_GIC);\n"
    "\n"
    "    s->pio = qdev_new(TYPE_AW_H3_PIO);\n"
    "    object_property_add_child(obj, \"pio\", OBJECT(s->pio));\n"
    "    object_unref(OBJECT(s->pio));\n"
    "\n"
    "    s->r_pio = qdev_new(TYPE_AW_H3_PIO);\n"
    "    object_property_set_bool(OBJECT(s->r_pio), \"rtc\", true,\n"
    "                             &error_fatal);\n"
    "    object_property_add_child(obj, \"r_pio\", OBJECT(s->r_pio));\n"
    "    object_unref(OBJECT(s->r_pio));\n"
    "\n"
    "    s->r_intc = qdev_new(TYPE_AW_H3_R_INTC);\n"
    "    object_property_add_child(obj, \"r_intc\", OBJECT(s->r_intc));\n"
    "    object_unref(OBJECT(s->r_intc));\n",
)

replace_once(
    "hw/arm/allwinner-h3.c",
    "    /* Timer */\n"
    "    sysbus_realize(SYS_BUS_DEVICE(&s->timer), &error_fatal);\n",
    "    /* Main PIO: PA0..PA21 (SPI 11) and PG0..PG13 (SPI 17). */\n"
    "    sysbus_realize(SYS_BUS_DEVICE(s->pio), &error_fatal);\n"
    "    sysbus_mmio_map(SYS_BUS_DEVICE(s->pio), 0, 0x01c20800);\n"
    "    sysbus_connect_irq(SYS_BUS_DEVICE(s->pio), 0,\n"
    "                       qdev_get_gpio_in(DEVICE(&s->gic),\n"
    "                                        AW_H3_GIC_SPI_PIO_PA));\n"
    "    sysbus_connect_irq(SYS_BUS_DEVICE(s->pio), 1,\n"
    "                       qdev_get_gpio_in(DEVICE(&s->gic),\n"
    "                                        AW_H3_GIC_SPI_PIO_PG));\n"
    "\n"
    "    /* RTC PIO: PL0..PL11 (SPI 45). */\n"
    "    sysbus_realize(SYS_BUS_DEVICE(s->r_pio), &error_fatal);\n"
    "    sysbus_mmio_map(SYS_BUS_DEVICE(s->r_pio), 0, 0x01f02c00);\n"
    "    sysbus_connect_irq(SYS_BUS_DEVICE(s->r_pio), 0,\n"
    "                       qdev_get_gpio_in(DEVICE(&s->gic),\n"
    "                                        AW_H3_GIC_SPI_R_PIO));\n"
    "\n"
    "    /* R_INTC external NMI is latched and delivered on GIC SPI 32. */\n"
    "    sysbus_realize(SYS_BUS_DEVICE(s->r_intc), &error_fatal);\n"
    "    sysbus_mmio_map(SYS_BUS_DEVICE(s->r_intc), 0, 0x01f00c00);\n"
    "    sysbus_connect_irq(SYS_BUS_DEVICE(s->r_intc), 0,\n"
    "                       qdev_get_gpio_in(DEVICE(&s->gic),\n"
    "                                        AW_H3_GIC_SPI_R_INTC_NMI));\n"
    "\n"
    "    /* Timer */\n"
    "    sysbus_realize(SYS_BUS_DEVICE(&s->timer), &error_fatal);\n",
)

replace_once(
    "tests/qtest/meson.build",
    "  (config_all_devices.has_key('CONFIG_ALLWINNER_A10')? "
    "['allwinner-gpio-test'] : [])\n",
    "  (config_all_devices.has_key('CONFIG_ALLWINNER_H3') ? "
    "['allwinner-h3-pio-test'] : []) + \\\n"
    "  (config_all_devices.has_key('CONFIG_ALLWINNER_A10')? "
    "['allwinner-gpio-test'] : [])\n",
)
PY

git -C "$QEMU_SRC" diff --check
printf 'Applied H3 PIO/R_PIO model and QTest fixture to %s\n' "$QEMU_SRC"
git -C "$QEMU_SRC" diff --stat
