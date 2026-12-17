// A real local broker process for the end-to-end tests: a throwaway data folder, a free port, the broker's own
// entry point. DUPLEX_BROKER_PYTHON names the Python that has the broker installed. When it is not set the tests
// skip, unless DUPLEX_SDK_REQUIRE_BROKER=1 (CI), which makes that a failure.
import { spawn, spawnSync } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const PAIRING = "pair-sdk-test";
export const ENROLLMENT = "enroll-sdk-test";
export const SERVICE_NAME = "sdk-service";
export const SERVICE_TOKEN = "service-sdk-test";

export interface Broker {
  url: string;
  stop(): Promise<void>;
}

export function brokerPython(): string | undefined {
  const python = process.env["DUPLEX_BROKER_PYTHON"];
  if (python && spawnSync(python, ["-c", "import duplex_broker"]).status === 0) return python;
  if (process.env["DUPLEX_SDK_REQUIRE_BROKER"] === "1") {
    throw new Error("the broker is not installed for the end-to-end tests (DUPLEX_BROKER_PYTHON)");
  }
  return undefined;
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      const port = typeof address === "object" && address ? address.port : 0;
      server.close(() => resolve(port));
    });
    server.on("error", reject);
  });
}

export async function startBroker(python: string): Promise<Broker> {
  const port = await freePort();
  const data = mkdtempSync(join(tmpdir(), "duplex-sdk-"));
  const child: ChildProcess = spawn(python, ["-m", "duplex_broker"], {
    env: {
      ...process.env,
      DUPLEX_PAIRING_CODE: PAIRING,
      DUPLEX_ENROLLMENT_TOKEN: ENROLLMENT,
      DUPLEX_SERVICES: JSON.stringify([{ name: SERVICE_NAME, token: SERVICE_TOKEN }]),
      DUPLEX_DATA_DIR: data,
      DUPLEX_HOST: "127.0.0.1",
      DUPLEX_PORT: String(port),
    },
    stdio: "ignore",
  });
  const url = `http://127.0.0.1:${port}`;
  const stop = async () => {
    if (child.exitCode === null) {
      const exited = new Promise((resolve) => child.once("exit", resolve));
      child.kill("SIGTERM");
      await exited;
    }
    rmSync(data, { recursive: true, force: true });
  };
  const deadline = Date.now() + 30_000;
  for (;;) {
    try {
      const response = await fetch(`${url}/health`);
      if (((await response.json()) as { ready?: boolean }).ready) return { url, stop };
    } catch {
      // not up yet
    }
    if (child.exitCode !== null || Date.now() > deadline) {
      await stop();
      throw new Error("the broker did not start");
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}
