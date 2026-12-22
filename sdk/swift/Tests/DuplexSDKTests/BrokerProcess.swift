import Foundation

@testable import DuplexSDK

#if canImport(FoundationNetworking)
    import FoundationNetworking
#endif

// A real local broker process for the end-to-end tests: a throwaway data folder, a free port, the broker's own entry
// point. DUPLEX_BROKER_PYTHON names the Python that has the broker installed. When it is not set the tests skip,
// unless DUPLEX_SDK_REQUIRE_BROKER=1 (CI), which makes that a failure.

let pairingCode = "pair-sdk-test"
let enrollmentToken = "enroll-sdk-test"
let serviceName = "sdk-service"
let serviceToken = "service-sdk-test"

func run(_ python: String, _ arguments: [String]) -> (status: Int32, output: String) {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: python)
    process.arguments = arguments
    let pipe = Pipe()
    process.standardOutput = pipe
    process.standardError = FileHandle.nullDevice
    do { try process.run() } catch { return (127, "") }
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    return (process.terminationStatus, String(decoding: data, as: UTF8.self))
}

/// Ask the child to end, and kill it when it does not within two seconds: a child of Foundation's Process can
/// start with SIGTERM blocked, so `terminate()` alone may leave it running and `waitUntilExit()` waiting.
func shutdown(_ process: Process) {
    guard process.isRunning else { return }
    process.terminate()
    let deadline = Date().addingTimeInterval(2)
    while process.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
    if process.isRunning { kill(process.processIdentifier, SIGKILL) }
    process.waitUntilExit()
}

var requireBroker: Bool { ProcessInfo.processInfo.environment["DUPLEX_SDK_REQUIRE_BROKER"] == "1" }

/// The Python with the broker installed, if there is one.
let brokerPython: String? = {
    guard let python = ProcessInfo.processInfo.environment["DUPLEX_BROKER_PYTHON"],
        run(python, ["-c", "import duplex_broker"]).status == 0
    else { return nil }
    return python
}()

struct StartError: Error, CustomStringConvertible { let description: String }

final class BrokerProcess {
    let url: String
    private let process: Process
    private let dataFolder: URL

    init(python: String) throws {
        let free = run(
            python,
            [
                "-c",
                "import socket; s = socket.socket(); s.bind(('127.0.0.1', 0)); print(s.getsockname()[1])",
            ])
        guard let port = Int(free.output.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            throw StartError(description: "no free port")
        }
        dataFolder = FileManager.default.temporaryDirectory.appendingPathComponent("duplex-sdk-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dataFolder, withIntermediateDirectories: true)
        url = "http://127.0.0.1:\(port)"
        process = Process()
        process.executableURL = URL(fileURLWithPath: python)
        process.arguments = ["-m", "duplex_broker"]
        var environment = ProcessInfo.processInfo.environment
        environment["DUPLEX_PAIRING_CODE"] = pairingCode
        environment["DUPLEX_ENROLLMENT_TOKEN"] = enrollmentToken
        environment["DUPLEX_SERVICES"] = "[{\"name\":\"\(serviceName)\",\"token\":\"\(serviceToken)\"}]"
        environment["DUPLEX_DATA_DIR"] = dataFolder.path
        environment["DUPLEX_HOST"] = "127.0.0.1"
        environment["DUPLEX_PORT"] = String(port)
        process.environment = environment
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try process.run()
    }

    func waitReady() async throws {
        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            if let health = URL(string: url + "/health"),
                let (data, _) = try? await URLSession.shared.data(from: health),
                let doc = try? JSONDecoder().decode(JSONValue.self, from: data), doc["ready"].bool == true
            {
                return
            }
            if !process.isRunning { break }
            try await Task.sleep(for: .milliseconds(100))
        }
        stop()
        throw StartError(description: "the broker did not start")
    }

    func stop() {
        shutdown(process)
        try? FileManager.default.removeItem(at: dataFolder)
    }
}

/// A stub that answers what the transport tests need: a redirect, and a 503 before each 200.
final class StubProcess {
    let url: String
    private let process: Process
    private let folder: URL

    static let script = """
        import json, socket, sys
        from http.server import BaseHTTPRequestHandler, HTTPServer
        flaky = {"n": 0}
        seen = []
        delegations = []
        class H(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                delegations.append([self.path, body])
                status = 503 if len(delegations) == 1 or self.path == "/api/adapter/tasks" else 200
                if body.get("idempotency_key") == "other": status = 404
                raw = b'{"id":"first"}'
                self.send_response(status); self.send_header("content-length", str(len(raw))); self.end_headers()
                self.wfile.write(raw)
            def do_GET(self):
                seen.append(self.headers.get("authorization"))
                if self.path == "/redirect":
                    self.send_response(302); self.send_header("Location", "http://127.0.0.1:9/elsewhere")
                    self.send_header("content-length", "0"); self.end_headers(); return
                if self.path == "/seen":
                    raw = json.dumps({"count": len(seen), "delegations": delegations}).encode()
                elif self.path == "/flaky":
                    flaky["n"] += 1
                    if flaky["n"] % 2 == 1:
                        raw = b'{"detail": "restarting"}'
                        self.send_response(503); self.send_header("content-length", str(len(raw))); self.end_headers()
                        self.wfile.write(raw); return
                    raw = b'{"ok": true}'
                else:
                    raw = json.dumps({"error": "forbidden", "detail": "bad token " + (self.headers.get("authorization") or "").removeprefix("Bearer ")}).encode()
                    self.send_response(403); self.send_header("content-length", str(len(raw))); self.end_headers()
                    self.wfile.write(raw); return
                self.send_response(200); self.send_header("content-length", str(len(raw))); self.end_headers()
                self.wfile.write(raw)
            def log_message(self, *a): pass
        server = HTTPServer(("127.0.0.1", 0), H)
        open(sys.argv[1], "w").write(str(server.server_port) + "\\n")
        server.serve_forever()
        """

    init(python: String) throws {
        folder = FileManager.default.temporaryDirectory.appendingPathComponent("duplex-sdk-stub-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = folder.appendingPathComponent("stub.py")
        try Self.script.write(to: file, atomically: true, encoding: .utf8)
        process = Process()
        process.executableURL = URL(fileURLWithPath: python)
        let portFile = folder.appendingPathComponent("port")
        process.arguments = ["-I", file.path, portFile.path]
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try process.run()
        let deadline = Date().addingTimeInterval(10)
        var port = ""
        while Date() < deadline {
            if let text = try? String(contentsOf: portFile, encoding: .utf8), text.hasSuffix("\n") {
                port = text.trimmingCharacters(in: .whitespacesAndNewlines)
                break
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        guard !port.isEmpty else {
            shutdown(process)
            try? FileManager.default.removeItem(at: folder)
            throw StartError(description: "the stub did not start")
        }
        url = "http://127.0.0.1:" + port
    }

    func stop() {
        shutdown(process)
        try? FileManager.default.removeItem(at: folder)
    }
}
