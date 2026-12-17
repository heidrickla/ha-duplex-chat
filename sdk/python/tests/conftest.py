"""A real local broker process for the end-to-end tests: a throwaway data folder, a free port, the broker's own
entry point. DUPLEX_BROKER_PYTHON names the Python that has the broker installed (default: this one). When the
broker is not importable the tests skip, unless DUPLEX_SDK_REQUIRE_BROKER=1 (CI), which makes that a failure."""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path

import pytest

PAIRING = "pair-sdk-test"
ENROLLMENT = "enroll-sdk-test"
SERVICE_NAME = "sdk-service"
SERVICE_TOKEN = "service-sdk-test"


@dataclass(frozen=True)
class Broker:
    url: str


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


@pytest.fixture(scope="session")
def broker() -> Iterator[Broker]:
    python = os.environ.get("DUPLEX_BROKER_PYTHON", sys.executable)
    probe = subprocess.run([python, "-c", "import duplex_broker"], capture_output=True)
    if probe.returncode != 0:
        if os.environ.get("DUPLEX_SDK_REQUIRE_BROKER") == "1":
            pytest.fail("the broker is not installed for the end-to-end tests (DUPLEX_BROKER_PYTHON)")
        pytest.skip("the broker is not installed; set DUPLEX_BROKER_PYTHON")
    port = _free_port()
    with tempfile.TemporaryDirectory(prefix="duplex-sdk-") as data:
        env = {
            **os.environ,
            "DUPLEX_PAIRING_CODE": PAIRING,
            "DUPLEX_ENROLLMENT_TOKEN": ENROLLMENT,
            "DUPLEX_SERVICES": json.dumps([{"name": SERVICE_NAME, "token": SERVICE_TOKEN}]),
            "DUPLEX_DATA_DIR": data,
            "DUPLEX_HOST": "127.0.0.1",
            "DUPLEX_PORT": str(port),
        }
        log = Path(data) / "broker.log"
        with log.open("wb") as out:
            process = subprocess.Popen([python, "-m", "duplex_broker"], env=env, stdout=out, stderr=out)
            try:
                url = f"http://127.0.0.1:{port}"
                deadline = time.monotonic() + 30
                ready = False
                while not ready and process.poll() is None and time.monotonic() < deadline:
                    try:
                        with urllib.request.urlopen(url + "/health", timeout=1) as r:
                            ready = bool(json.loads(r.read()).get("ready"))
                    except OSError:
                        time.sleep(0.1)
                if not ready:
                    pytest.fail("the broker did not start: " + log.read_text(errors="replace")[-500:])
                yield Broker(url)
            finally:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
