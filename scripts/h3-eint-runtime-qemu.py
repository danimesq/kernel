#!/usr/bin/env python3
"""Run the real H3 Redox kernel under QEMU TCG and inject live PIO EINTs."""

from __future__ import annotations

import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from elftools.elf.elffile import ELFFile
from elftools.elf.sections import SymbolTableSection


STATE_FIELDS = (
    "magic",
    "ready",
    "setup_errors",
    "root_spi11",
    "root_spi17",
    "root_spi45",
    "main_bank0",
    "main_bank1",
    "rtc_bank0",
    "w1c_writes",
    "w1c_main_bank0",
    "w1c_main_bank1",
    "w1c_rtc_bank0",
    "gic_eoi_total",
    "gic_eoi_spi11",
    "gic_eoi_spi17",
    "gic_eoi_spi45",
    "pa0",
    "pa5",
    "pg13",
    "pl11",
    "sequence",
    "last_w1c_sequence",
    "last_eoi_sequence",
    "root_spi32",
    "gic_eoi_spi32",
    "nmi",
    "nmi_ack",
    "nmi_parent_mask",
    "nmi_parent_unmask",
    "nmi_trigger_flags",
)
STATE_MAGIC = 0x48334549
NMI_TRIGGERS = {
    "level-low": {"flags": 8, "ctrl": 0, "idle": 1, "active": 0, "edge": False},
    "falling-edge": {"flags": 2, "ctrl": 1, "idle": 1, "active": 0, "edge": True},
    "level-high": {"flags": 4, "ctrl": 2, "idle": 0, "active": 1, "edge": False},
    "rising-edge": {"flags": 1, "ctrl": 3, "idle": 0, "active": 1, "edge": True},
}
PAGE_MASK = 0xFFF
TIMEOUT_SECONDS = 180


def die(message: str) -> None:
    raise SystemExit(f"ERROR: {message}")


def kernel_probe_symbol(kernel_elf: Path) -> tuple[int, int]:
    """Return (probe symbol VA, page-rounded lowest PT_LOAD VA)."""
    with kernel_elf.open("rb") as stream:
        elf = ELFFile(stream)
        load_segments = [
            segment
            for segment in elf.iter_segments()
            if segment["p_type"] == "PT_LOAD"
        ]
        if not load_segments:
            die("kernel ELF has no PT_LOAD segments")

        virtual_base = min(
            int(segment["p_vaddr"]) & ~PAGE_MASK for segment in load_segments
        )

        symbol_value = None
        for section in elf.iter_sections():
            if isinstance(section, SymbolTableSection):
                symbol = section.get_symbol_by_name("H3_EINT_PROBE_STATE")
                if symbol:
                    symbol_value = int(symbol[0]["st_value"])
                    break

        if symbol_value is None:
            die("H3_EINT_PROBE_STATE is missing from the kernel ELF symbol table")
        if symbol_value < virtual_base:
            die("probe symbol precedes the kernel PT_LOAD image")

        return symbol_value, virtual_base


class QTestClient:
    """Minimal client for the QTest protocol while the guest uses TCG."""

    def __init__(self, connection: socket.socket):
        self.connection = connection
        self.reader = connection.makefile("r", encoding="ascii", newline="\n")

    def command(self, command: str) -> str:
        self.connection.sendall((command + "\n").encode("ascii"))
        return self._read_response(command)

    def commands(self, commands: list[str]) -> None:
        # Send independent pin transitions as one QTest input batch. QEMU's
        # server drains every complete line from the same input buffer before
        # returning to the main loop, while TCG continues to execute the CPU.
        payload = "".join(command + "\n" for command in commands)
        self.connection.sendall(payload.encode("ascii"))
        for command in commands:
            self._read_response(command)

    def _read_response(self, command: str) -> str:
        while True:
            line = self.reader.readline()
            if not line:
                die(f"QEMU closed the QTest socket while running: {command}")
            line = line.strip()
            if line.startswith(("OK", "ERR", "FAIL")):
                if not line.startswith("OK"):
                    die(f"QTest command failed ({command}): {line}")
                return line

    def write32(self, address: int, value: int) -> None:
        self.command(f"writel 0x{address:x} 0x{value:x}")

    def set_input(self, device: str, name: str, pin: int, level: int) -> None:
        self.command(f"set_irq_in {device} {name} {pin} {level}")

    def read32(self, address: int) -> int:
        response = self.command(f"readl 0x{address:x}")
        match = re.search(r"0x([0-9a-fA-F]+)", response)
        if not match:
            die(f"unparseable QTest read response at 0x{address:x}: {response}")
        return int(match.group(1), 16)

    def read_state(self, base: int) -> dict[str, int]:
        return {
            name: self.read32(base + index * 4)
            for index, name in enumerate(STATE_FIELDS)
        }


class QMPClient:
    """Small QMP client used to pause the guest while arming banked inputs."""

    def __init__(self, connection: socket.socket):
        self.connection = connection
        self.reader = connection.makefile("r", encoding="utf-8", newline="\n")
        greeting = json.loads(self.reader.readline())
        if "QMP" not in greeting:
            die("QMP greeting was not received")
        self.command("qmp_capabilities")

    def command(self, name: str, arguments: dict | None = None):
        request = {"execute": name}
        if arguments is not None:
            request["arguments"] = arguments
        self.connection.sendall(
            (json.dumps(request) + "\r\n").encode("utf-8")
        )
        while True:
            line = self.reader.readline()
            if not line:
                die(f"QEMU closed the QMP socket while running {name}")
            response = json.loads(line)
            if "return" in response:
                return response["return"]
            if "error" in response:
                die(f"QMP {name} failed: {response['error']}")


def wait_for_socket(path: Path, timeout: float = 30) -> socket.socket:
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            connection.connect(str(path))
            connection.settimeout(5)
            return connection
        except OSError as error:
            last_error = error
            time.sleep(0.1)
    die(f"could not connect to QEMU QMP socket {path}: {last_error}")


def wait_for_qtest(listener: socket.socket, process: subprocess.Popen, timeout: float = 45) -> socket.socket:
    listener.settimeout(0.5)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            die(f"QEMU exited before opening QTest (status {process.returncode})")
        try:
            connection, _ = listener.accept()
            connection.settimeout(5)
            return connection
        except socket.timeout:
            continue
    die("QEMU did not connect to the QTest control socket")


def wait_for_serial(path: Path, needles: tuple[str, ...], timeout: float = TIMEOUT_SECONDS) -> str:
    deadline = time.monotonic() + timeout
    latest = ""
    while time.monotonic() < deadline:
        try:
            latest = path.read_text(errors="replace")
        except FileNotFoundError:
            pass
        if all(needle in latest for needle in needles):
            return latest
        time.sleep(0.2)
    missing = [needle for needle in needles if needle not in latest]
    die(
        "H3 guest did not reach required serial markers "
        f"{missing}; QEMU serial log follows:\n{latest[-12000:]}"
    )


def wait_for_state(
    qtest: QTestClient,
    state_address: int,
    predicate,
    description: str,
    timeout: float = 15,
    interval: float = 0.1,
) -> dict[str, int]:
    deadline = time.monotonic() + timeout
    latest: dict[str, int] = {}
    while time.monotonic() < deadline:
        latest = qtest.read_state(state_address)
        if predicate(latest):
            return latest
        time.sleep(interval)
    die(f"timeout waiting for {description}; last probe state: {latest}")


def main() -> None:
    if len(sys.argv) != 4:
        die(
            "usage: test-h3-eint-runtime-qemu.py "
            "QEMU_SYSTEM_ARM SD_IMAGE KERNEL_ELF"
        )

    trigger_name = os.environ.get("H3_NMI_TRIGGER", "level-high").strip().lower()
    trigger = NMI_TRIGGERS.get(trigger_name)
    if trigger is None:
        die(f"unsupported H3_NMI_TRIGGER: {trigger_name}")

    qemu = Path(sys.argv[1]).resolve()
    sd_image = Path(sys.argv[2]).resolve()
    kernel_elf = Path(sys.argv[3]).resolve()
    for path in (qemu, sd_image, kernel_elf):
        if not path.is_file():
            die(f"input file does not exist: {path}")

    symbol_va, kernel_virtual_base = kernel_probe_symbol(kernel_elf)

    with tempfile.TemporaryDirectory(prefix="redox-h3-eint-") as temp:
        root = Path(temp)
        qtest_path = root / "qtest.sock"
        qmp_path = root / "qmp.sock"
        serial_path = root / "serial.log"
        qemu_stderr_path = root / "qemu.stderr"

        # QEMU connects to the host's QTest listener. QTest remains available
        # while TCG runs the real guest, unlike the qtest accelerator.
        qtest_listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        qtest_listener.bind(str(qtest_path))
        qtest_listener.listen(1)

        command = [
            str(qemu),
            "-machine", "orangepi-pc",
            "-m", "1G",
            "-accel", "tcg,thread=multi",
            "-display", "none",
            "-serial", f"file:{serial_path}",
            "-monitor", "none",
            "-qmp", f"unix:{qmp_path},server=on,wait=off",
            "-qtest", f"unix:{qtest_path}",
            "-qtest-log", "none",
            "-no-reboot",
            "-no-shutdown",
            # One-shot hardware race: PA5 rises inside the PA0 W1C MMIO write.
            "-global", "allwinner-h3-pio.inject-pa5-on-w1c=on",
            "-sd", str(sd_image),
        ]

        process = None
        qtest = None
        qmp = None
        try:
            with qemu_stderr_path.open("wb") as stderr:
                process = subprocess.Popen(
                    command,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=stderr,
                )

            qtest_connection = wait_for_qtest(qtest_listener, process)
            qtest = QTestClient(qtest_connection)
            qmp = QMPClient(wait_for_socket(qmp_path))

            # Establish the electrically inactive state before the kernel
            # configures/enables the selected level-sensitive NMI mode.
            qmp.command("stop")
            qtest.set_input("/machine/soc/r_intc", "NMI", 0, trigger["idle"])
            qmp.command("cont")

            serial = wait_for_serial(
                serial_path,
                (
                    "ARMV7: KERNEL PHYSICAL=",
                    "ARMV7: H3 EINT PROBE READY",
                    "ARMV7: KMAIN ENTERING SCHEDULER",
                ),
            )

            physical_match = re.search(
                r"ARMV7: KERNEL PHYSICAL=0x([0-9A-Fa-f]+)", serial
            )
            if not physical_match:
                die("the H3 loader did not report the physical kernel allocation")
            kernel_physical_base = int(physical_match.group(1), 16)
            state_address = kernel_physical_base + (symbol_va - kernel_virtual_base)

            print(
                "H3 EINT probe RAM address: "
                f"PA=0x{state_address:08x} "
                f"(kernel PA=0x{kernel_physical_base:08x}, "
                f"symbol VA=0x{symbol_va:08x})"
            )

            # Freeze the guest while arming inputs. Read the one-shot race
            # hook from the exact main PIO instance so a missing -global
            # default cannot masquerade as a kernel dispatch failure.
            qmp.command("stop")
            nmi_ctrl = qtest.read32(0x01F00C0C)
            if nmi_ctrl != trigger["ctrl"]:
                die(
                    f"R_INTC NMI_CTRL mismatch for {trigger_name}: "
                    f"expected {trigger['ctrl']}, observed {nmi_ctrl}"
                )
            pio_path = "/machine/soc/pio"
            injection_armed = qmp.command(
                "qom-get",
                {"path": pio_path, "property": "inject-pa5-on-w1c"},
            )
            if injection_armed is not True:
                die(
                    "QEMU main PIO did not arm inject-pa5-on-w1c; "
                    f"QOM readback={injection_armed!r}"
                )

            # Configure the physical pin muxes as EINT inputs. The kernel
            # configures IRQ trigger modes and owns all interrupt enables.
            qtest.write32(0x01C20800, 0x00600006)  # PA0 + PA5 = function 6
            qtest.write32(0x01C208DC, 0x00600000)  # PG13 = function 6
            qtest.write32(0x01F02C04, 0x00006000)  # PL11 = function 6

            main_mux = qtest.read32(0x01C20800)
            main_irq_cfg = qtest.read32(0x01C20A00)
            main_irq_ctrl = qtest.read32(0x01C20A10)
            if any(
                ((main_mux >> shift) & 0xF) != 0x6
                for shift in (0, 20)
            ):
                die(f"PA0/PA5 pinmux readback is not EINT: 0x{main_mux:08x}")
            if any(
                ((main_irq_cfg >> shift) & 0xF) != 0
                for shift in (0, 20)
            ):
                die(
                    "PA0/PA5 trigger readback is not rising-edge: "
                    f"0x{main_irq_cfg:08x}"
                )
            if (main_irq_ctrl & 0x21) != 0x21:
                die(
                    "PA0/PA5 interrupt enable readback mismatch: "
                    f"0x{main_irq_ctrl:08x}"
                )
            print(
                "H3 PIO race setup: "
                f"hook={injection_armed} mux=0x{main_mux:08x} "
                f"irq_cfg=0x{main_irq_cfg:08x} "
                f"irq_ctrl=0x{main_irq_ctrl:08x}"
            )

            qtest.set_input("/machine/soc/pio", "PA", 0, 0)
            qtest.set_input("/machine/soc/pio", "PA", 5, 0)
            qtest.set_input("/machine/soc/pio", "PG", 13, 0)
            qtest.set_input("/machine/soc/r_pio", "PL", 11, 1)
            qtest.set_input("/machine/soc/r_intc", "NMI", 0, trigger["idle"])

            # Prove the model can generate PA5 independently of the race hook.
            # Clear this test edge while the guest is paused, then restore PA5
            # low so the one-shot hook can inject a fresh rising edge in PA0 W1C.
            qtest.set_input("/machine/soc/pio", "PA", 5, 1)
            manual_pa5_status = qtest.read32(0x01C20A14)
            if not (manual_pa5_status & (1 << 5)):
                die(
                    "manual PA5 rising edge did not latch in Main PIO: "
                    f"status=0x{manual_pa5_status:08x}"
                )
            qtest.write32(0x01C20A14, 1 << 5)
            qtest.set_input("/machine/soc/pio", "PA", 5, 0)
            cleared_pa5_status = qtest.read32(0x01C20A14)
            if cleared_pa5_status & (1 << 5):
                die(
                    "manual PA5 cleanup left a pending status bit: "
                    f"status=0x{cleared_pa5_status:08x}"
                )
            hook_before_resume = qmp.command(
                "qom-get",
                {"path": pio_path, "property": "inject-pa5-on-w1c"},
            )
            if hook_before_resume is not True:
                die(
                    "manual PA5 validation unexpectedly consumed race hook: "
                    f"QOM readback={hook_before_resume!r}"
                )
            print(
                "H3 PIO manual PA5 edge PASS: "
                f"latched=0x{manual_pa5_status:08x} "
                f"cleared=0x{cleared_pa5_status:08x}"
            )

            qmp.command("cont")

            # A single PA0 edge causes the QEMU model to raise PA5 from inside
            # PA0's W1C transaction. The guest must discover PA5 in its next
            # bounded drain pass without losing it to a second W1C.
            qtest.set_input("/machine/soc/pio", "PA", 0, 1)
            after_pa0 = wait_for_state(
                qtest,
                state_address,
                lambda state: state["pa0"] == 1,
                "PA0 VIRQ delivery",
            )
            hook_after_pa0 = qmp.command(
                "qom-get",
                {"path": pio_path, "property": "inject-pa5-on-w1c"},
            )
            injected_pa5_status = qtest.read32(0x01C20A14)
            if hook_after_pa0 is not False:
                die(
                    "PA0 W1C did not consume the one-shot PA5 race hook: "
                    f"QOM readback={hook_after_pa0!r}; "
                    f"status=0x{injected_pa5_status:08x}; state={after_pa0}"
                )
            print(
                "H3 PIO PA0 W1C consumed PA5 race hook: "
                f"status=0x{injected_pa5_status:08x}"
            )
            after_pa = wait_for_state(
                qtest,
                state_address,
                lambda state: state["pa5"] == 1,
                "PA5 VIRQ delivery after its in-W1C injection",
            )

            # Inject two independent parent domains as one live QTest
            # batch. The guest is never paused here: GIC SPI 17 and SPI 45
            # can become pending while the PA cascade is completing its EOI.
            qtest.commands(
                [
                    "set_irq_in /machine/soc/pio PG 13 1",
                    "set_irq_in /machine/soc/r_pio PL 11 0",
                ]
            )

            final_state = wait_for_state(
                qtest,
                state_address,
                lambda state: (
                    state["pg13"] == 1
                    and state["pl11"] == 1
                    and state["gic_eoi_spi17"] >= 1
                    and state["gic_eoi_spi45"] >= 1
                ),
                "PG13 and PL11 deliveries through the GIC and VIRQ dispatcher",
            )

            # Assert the local NMI only after PIO deliveries have completed.
            # The kernel configured level-high and ACKs through the R_INTC VIRQ.
            qtest.set_input("/machine/soc/r_intc", "NMI", 0, trigger["active"])

            def nmi_delivery_complete(state: dict[str, int]) -> bool:
                common = (
                    state["nmi"] >= 1
                    and state["root_spi32"] >= 1
                    and state["nmi_ack"] >= 1
                    and state["gic_eoi_spi32"] >= 1
                )
                if trigger["edge"]:
                    return common
                return (
                    common
                    and state["nmi_parent_mask"] >= 1
                    and state["nmi_parent_unmask"] >= 1
                )

            nmi_state = wait_for_state(
                qtest,
                state_address,
                nmi_delivery_complete,
                f"local R_INTC {trigger_name} NMI delivery and ACK",
                interval=0.005,
            )
            eoi_before_deassert = nmi_state["gic_eoi_spi32"]
            ack_before_deassert = nmi_state["nmi_ack"]
            qtest.set_input("/machine/soc/r_intc", "NMI", 0, trigger["idle"])

            if trigger["edge"]:
                # Edge modes ACK their local latch before the root GIC EOI.
                # Deassertion must leave the latch clear and must not fabricate
                # a second delivery or parent mask/unmask cycle.
                edge_deadline = time.monotonic() + 1
                while time.monotonic() < edge_deadline:
                    pending = qtest.read32(0x01F00C10) & 1
                    final_state = qtest.read_state(state_address)
                    if pending == 0 and final_state["gic_eoi_spi32"] >= 1:
                        break
                    time.sleep(0.005)
                else:
                    die(
                        f"R_INTC {trigger_name} latch did not clear: "
                        f"pending=0x{pending:x}; state={final_state}"
                    )
            else:
                # A level source remains latched until the kernel services the
                # post-deassertion delivery. Require a fresh ACK and root EOI.
                deassert_deadline = time.monotonic() + 5
                while time.monotonic() < deassert_deadline:
                    pending = qtest.read32(0x01F00C10) & 1
                    final_state = qtest.read_state(state_address)
                    if (
                        pending == 0
                        and final_state["gic_eoi_spi32"] > eoi_before_deassert
                        and final_state["nmi_ack"] > ack_before_deassert
                    ):
                        break
                    time.sleep(0.005)
                else:
                    die(
                        f"R_INTC {trigger_name} latch did not clear after deassertion: "
                        f"pending=0x{pending:x}; state={final_state}"
                    )

            # Freeze the guest only after every expected GIC EOI has completed,
            # then take one stable mailbox snapshot for exact count assertions.
            qmp.command("stop")
            final_state = qtest.read_state(state_address)

            if final_state["magic"] != STATE_MAGIC or final_state["ready"] != 1:
                die(f"probe mailbox magic/ready mismatch: {final_state}")
            if final_state["setup_errors"] != 0:
                die(f"kernel probe setup reported errors: {final_state}")

            expected = {
                "pa0": 1,
                "pa5": 1,
                "pg13": 1,
                "pl11": 1,
                "root_spi11": 1,
                "root_spi17": 1,
                "root_spi45": 1,
                "main_bank0": 1,
                "main_bank1": 1,
                "rtc_bank0": 1,
                "gic_eoi_spi11": 1,
                "gic_eoi_spi17": 1,
                "gic_eoi_spi45": 1,
            }
            for field, value in expected.items():
                if final_state[field] != value:
                    die(
                        f"unexpected {field}: expected {value}, "
                        f"observed {final_state[field]}; state={final_state}"
                    )

            if final_state["w1c_main_bank0"] != 0x21:
                die(
                    "PA0/PA5 W1C mask did not preserve the event injected "
                    f"during acknowledgement: {final_state}"
                )
            if final_state["w1c_main_bank1"] != (1 << 13):
                die(f"PG13 W1C mask mismatch: {final_state}")
            if final_state["w1c_rtc_bank0"] != (1 << 11):
                die(f"PL11 W1C mask mismatch: {final_state}")
            if final_state["nmi_trigger_flags"] != trigger["flags"]:
                die(
                    f"kernel probe selected wrong NMI trigger flags for {trigger_name}: "
                    f"{final_state}"
                )
            if final_state["root_spi32"] < 1 or final_state["gic_eoi_spi32"] < 1:
                die(f"local R_INTC NMI did not reach/complete its GIC parent: {final_state}")
            if final_state["nmi"] < 1 or final_state["nmi_ack"] < 1:
                die(f"local R_INTC NMI VIRQ/ACK was not observed: {final_state}")
            if trigger["edge"]:
                if final_state["nmi_parent_mask"] != 0 or final_state["nmi_parent_unmask"] != 0:
                    die(f"edge-triggered NMI unexpectedly masked its GIC parent: {final_state}")
                if final_state["nmi"] != 1 or final_state["nmi_ack"] != 1:
                    die(f"edge-triggered NMI was duplicated or ACKed more than once: {final_state}")
            elif final_state["nmi_parent_mask"] < 1 or final_state["nmi_parent_unmask"] < 1:
                die(f"local R_INTC level parent was not masked and re-enabled: {final_state}")
            if qtest.read32(0x01F00C10) & 1:
                die("R_INTC NMI latch remained pending after input deassertion")
            if final_state["last_eoi_sequence"] <= final_state["last_w1c_sequence"]:
                die(
                    "GIC EOI was not recorded after the final local PIO W1C: "
                    f"{final_state}"
                )

            print("PASS: live Allwinner H3 PIO → GICv2 → ARMv7 IRQ dispatcher → VIRQ")
            print("PASS: PA0 and PA5 both delivered; PA5 was injected inside PA0 W1C")
            print("PASS: independent PG13 and PL11 parent lines delivered")
            print("PASS: all three PIO cascade parents received GIC EOIs after local W1C")
            print(
                f"PASS: local R_INTC {trigger_name} NMI reached its two-cell VIRQ "
                "with mode-correct ACK/parent behavior"
            )
            print("H3 EINT/NMI runtime counters:")
            for field in STATE_FIELDS:
                print(f"  {field:22s} = 0x{final_state[field]:08x}")

        finally:
            if qmp is not None:
                try:
                    qmp.command("quit")
                except Exception:
                    pass
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
            if qtest is not None:
                try:
                    qtest.connection.close()
                except OSError:
                    pass
            qtest_listener.close()
            if qemu_stderr_path.exists():
                stderr = qemu_stderr_path.read_text(errors="replace")
                if process is not None and process.returncode not in (0, None):
                    print(stderr[-8000:], file=sys.stderr)

            # Preserve serial evidence even when an assertion above fails.
            serial_destination = os.environ.get("H3_EINT_SERIAL_LOG")
            if serial_destination and serial_path.exists():
                destination = Path(serial_destination)
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(serial_path, destination)

            stderr_destination = os.environ.get("H3_EINT_QEMU_STDERR_LOG")
            if stderr_destination and qemu_stderr_path.exists():
                destination = Path(stderr_destination)
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(qemu_stderr_path, destination)


if __name__ == "__main__":
    main()
