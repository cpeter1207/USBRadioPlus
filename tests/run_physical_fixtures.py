"""Run current-SDK physical Rust cases with process-local PTYs and the real provider DSOs."""

import json
import os
import pty
import shlex
import subprocess
import sys
from contextlib import ExitStack
from pathlib import Path

DRIVER = "usbradioplus_driver"
STATION = "usbradioplus_station"
SERIAL_FAULT = "physical_serial_failure_preserves_other_inputs_and_interlocks_parallel_edges"
DRIVER_CASES = (
    ("physical_serial_station_drives_and_reads_the_dedicated_uart", False),
    (SERIAL_FAULT, False),
    (SERIAL_FAULT, True),
    ("physical_pending_cat_query_expires_held_key_before_reply", False),
    ("physical_failed_serial_start_retires_on_the_station_owner", False),
    ("physical_pending_cat_preserves_confirmed_key_in_tx_callback", False),
    ("physical_cat_fails_closed_and_retries_terminal_readback", False),
    ("physical_remote_station_holds_cat_port_until_worker_stop", False),
)
STATION_CASES = ("physical_remote_inverted_carrier_expiry", "physical_remote_inverted_tone_expiry")


def test_binaries(cargo):
    """Use Cargo's exact artifacts even when other build fingerprints are present."""
    result = subprocess.run(
        [
            *shlex.split(cargo),
            "test",
            "--workspace",
            "--all-targets",
            "--locked",
            "--no-run",
            "--message-format=json",
        ],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    )
    executables = {}
    for line in result.stdout.splitlines():
        event = json.loads(line)
        if event["reason"] != "compiler-artifact" or not event["profile"]["test"]:
            continue
        name = event["target"]["name"]
        if name in (DRIVER, STATION) and event["executable"]:
            if name in executables:
                raise RuntimeError(f"multiple test executables for {name}")
            executables[name] = event["executable"]
    return executables


def run_case(binary, name, environment):
    """A renamed or missing test must fail the gate even though libtest accepts empty filters."""
    result = subprocess.run(
        [binary, "--ignored", "--exact", name],
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=40,
        check=False,
    )
    print(result.stdout, end="", flush=True)
    result.check_returncode()
    if f"test {name} ... ok" not in result.stdout.splitlines():
        raise RuntimeError(f"expected the exact ignored test to run: {name}")


def main(cargo, fixture, radio, gpio):
    binaries = test_binaries(cargo)
    for name in STATION_CASES:
        run_case(
            binaries[STATION],
            f"runtime::tests::{name}",
            {**os.environ, "LD_PRELOAD": str(Path(radio).resolve(strict=True))},
        )

    # The syscall fixture comes from tests/modem_ioctl.c at pinned GPIO commit 66726ead.
    # Only the child test process preloads it, and each run owns distinct device identities.
    shim = Path(fixture).resolve(strict=True)
    gpio = Path(gpio).resolve(strict=True)
    preload = f"{shim}:{gpio}:libhamlib.so.4"
    for name, independent in DRIVER_CASES:
        with ExitStack() as stack:
            env = {**os.environ, "LD_PRELOAD": preload}
            env.pop("RPT_TEST_INDEPENDENT_INPUTS", None)
            for key in ("RPT_TEST_MODEM_TTY", "RPT_TEST_KEYBOARD", "RPT_TEST_PARALLEL"):
                master, slave = pty.openpty()
                stack.callback(os.close, master)
                stack.callback(os.close, slave)
                env[key] = os.ttyname(slave)
            if independent:
                env["RPT_TEST_INDEPENDENT_INPUTS"] = "1"
            run_case(binaries[DRIVER], f"hardware_host::tests::{name}", env)


if __name__ == "__main__":
    main(*sys.argv[1:])
