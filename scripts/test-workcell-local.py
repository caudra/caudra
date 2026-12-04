#!/usr/bin/env python3
"""Run the real authenticated remote adapter suite, without external services."""

import contextlib
import http.client
import http.server
import json
import os
import secrets
import signal
import socket
import ssl
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import ClassVar


@contextlib.contextmanager
def child(args, **kwargs):
    process = subprocess.Popen(args, start_new_session=True, umask=0o077, **kwargs)
    try:
        yield process
    finally:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
        finally:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


def initialize_fixture_root(root, home):
    (root / "nested").mkdir()
    (root / "fixture.txt").write_text("original\n")
    (root / "nested" / "fixture.txt").write_text("nested original\n")
    (root / "AGENTS.md").write_text("Remote integration instruction sentinel.\n")
    # Workcell declares this basename; a Caudra that cannot account for it used
    # to lose the whole manifest, so the fixture carries one.
    (root / "AGENTS.local.md").write_text("Remote integration overlay sentinel.\n")
    (root / ".agents" / "skills" / "fixture").mkdir(parents=True)
    (root / ".agents" / "skills" / "fixture" / "SKILL.md").write_text(
        "---\nname: fixture\ndescription: Integration sentinel\n---\nFixture skill body.\n"
    )
    for args in (
        ["init", "-q"],
        ["add", "."],
        [
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "-qm",
            "fixture",
        ],
    ):
        subprocess.run(
            ["git", *args],
            cwd=root,
            check=True,
            timeout=10,
            env={"PATH": os.environ["PATH"], "HOME": str(home)},
        )


def main():
    binary = Path(os.environ["WORKCELL_TEST_BINARY"]).resolve(strict=True)
    fault_mode = os.environ.get("WORKCELL_TEST_FAULT_MODE", "disconnect")
    assert fault_mode in ("disconnect", "http503"), fault_mode
    repo = Path(__file__).resolve().parent.parent
    with tempfile.TemporaryDirectory(
        prefix="caudra-workcell-integration-"
    ) as directory:
        temp = Path(directory)
        for name in ("root", "snapshots", "transfers", "state", "config", "home"):
            (temp / name).mkdir(mode=0o700)
        root = temp / "root"
        initialize_fixture_root(root, temp / "home")
        token = temp / "token"
        token.write_text(secrets.token_hex(32))
        token.chmod(0o600)
        ca, key = temp / "ca.pem", temp / "key.pem"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                str(key),
                "-out",
                str(ca),
                "-days",
                "1",
                "-subj",
                "/CN=Caudra local integration",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=20,
        )
        key.chmod(0o600)
        leaf_key, leaf = temp / "leaf-key.pem", temp / "leaf.pem"
        request, extensions = temp / "leaf.csr", temp / "extensions"
        extensions.write_text(
            "subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n"
        )
        for command in (
            [
                "openssl",
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                str(leaf_key),
                "-out",
                str(request),
                "-subj",
                "/CN=localhost",
            ],
            [
                "openssl",
                "x509",
                "-req",
                "-in",
                str(request),
                "-CA",
                str(ca),
                "-CAkey",
                str(key),
                "-CAcreateserial",
                "-out",
                str(leaf),
                "-days",
                "1",
                "-extfile",
                str(extensions),
            ],
        ):
            subprocess.run(
                command,
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=20,
            )
        leaf_key.chmod(0o600)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]

        class Proxy(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            execute_requests: ClassVar[list[tuple[object, object, object]]] = []
            provider_requests: ClassVar[list[dict[str, object]]] = []
            fault_lock = threading.Lock()
            mcp_methods: ClassVar[list[str]] = []
            rpc_active: ClassVar[dict] = {}
            operation_states: ClassVar[dict] = {}
            preparation_tools: ClassVar[dict[str, str]] = {}
            operation_limits: ClassVar[dict] = {}
            prepare_barrier: ClassVar[threading.Barrier | None] = None

            def log_message(self, format: str, *args: object) -> None:
                pass

            def forward(self):
                connection = http.client.HTTPConnection("127.0.0.1", port, timeout=35)
                rpc_key = None
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                    if length > 8 * 1024 * 1024:
                        self.send_error(413)
                        return
                    headers = {
                        k: v
                        for k, v in self.headers.items()
                        if k.lower() not in ("host", "connection", "transfer-encoding")
                    }
                    request_body = self.rfile.read(length)
                    if self.path.startswith("/files"):
                        assert self.path.startswith("/files?reviewed=v1&"), self.path
                    if self.path == "/v1/messages":
                        self.provider_requests.append(json.loads(request_body))
                        events = [
                            {
                                "type": "message_start",
                                "message": {
                                    "id": "fixture",
                                    "type": "message",
                                    "role": "assistant",
                                    "model": "claude-sonnet-4-6",
                                    "content": [],
                                    "usage": {"input_tokens": 1, "output_tokens": 0},
                                },
                            },
                            {
                                "type": "content_block_start",
                                "index": 0,
                                "content_block": {"type": "text", "text": ""},
                            },
                            {
                                "type": "content_block_delta",
                                "index": 0,
                                "delta": {
                                    "type": "text_delta",
                                    "text": "Synthetic provider sentinel.",
                                },
                            },
                            {"type": "content_block_stop", "index": 0},
                            {
                                "type": "message_delta",
                                "delta": {"stop_reason": "end_turn"},
                                "usage": {"output_tokens": 1},
                            },
                            {"type": "message_stop"},
                        ]
                        body = "".join(
                            f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
                            for event in events
                        ).encode()
                        self.send_response(200)
                        self.send_header("Content-Type", "text/event-stream")
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                        return
                    method = (
                        json.loads(request_body).get("method")
                        if request_body and self.path == "/mcp"
                        else None
                    )
                    if method:
                        self.mcp_methods.append(method)
                        request = json.loads(request_body)
                        rpc_key = f"{self.client_address[1]}:{request['id']}"
                        with self.fault_lock:
                            self.rpc_active[rpc_key] = {
                                "method": method,
                                "tool": request.get("params", {}).get("tool"),
                            }
                    if (
                        method == "ai.workcell/watch-open"
                        and (
                            temp / "drop-operation-response.watch-unavailable"
                        ).exists()
                    ):
                        assert (
                            self.headers.get("Authorization")
                            == "Bearer " + token.read_text()
                        )
                        body = json.dumps(
                            {
                                "jsonrpc": "2.0",
                                "id": request["id"],
                                "error": {
                                    "code": -32000,
                                    "message": "injected watch setup refusal",
                                    "data": {
                                        "code": "watch_unavailable",
                                        "phase": "setup",
                                    },
                                },
                            }
                        ).encode()
                        self.send_response(400)
                        self.send_header("Content-Type", "application/json")
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                        return
                    batch_gate = temp / "batch-execute-gate"
                    if method == "ai.workcell/prepare":
                        with self.fault_lock:
                            arm = temp / "batch-prepare-barrier"
                            if arm.exists():
                                arm.unlink()
                                type(self).prepare_barrier = threading.Barrier(3)
                            barrier = self.prepare_barrier
                        if barrier is not None:
                            barrier.wait(timeout=15)
                            with self.fault_lock:
                                if self.prepare_barrier is barrier:
                                    type(self).prepare_barrier = None
                    if method in (
                        "ai.workcell/execute",
                        "ai.workcell/status",
                        "ai.workcell/cancel",
                    ):
                        with (
                            self.fault_lock,
                            (temp / "batch-rpc-trace").open("a") as trace,
                        ):
                            trace.write(
                                json.dumps(
                                    {
                                        "method": method,
                                        "params": json.loads(request_body)["params"],
                                    }
                                )
                                + "\n"
                            )
                    hold_execute = False
                    if method == "ai.workcell/execute":
                        with self.fault_lock:
                            preparation_id = json.loads(request_body)["params"][
                                "preparationId"
                            ]
                            if (
                                batch_gate.exists()
                                and self.preparation_tools.get(preparation_id)
                                == "shell"
                            ):
                                batch_gate.unlink()
                                hold_execute = True
                    if hold_execute:
                        batch_gate.with_suffix(".entered").touch()
                        deadline = time.monotonic() + 20
                        while not batch_gate.with_suffix(".release").exists():
                            if time.monotonic() >= deadline:
                                self.send_error(504, "fixture execute gate timed out")
                                return
                            time.sleep(0.01)
                    if (
                        method
                        in (
                            "ai.workcell/transfer/publicationStatus",
                            "ai.workcell/transfer/directoryStatus",
                        )
                        and (temp / "drop-operation-response.unknown").exists()
                    ):
                        request = json.loads(request_body)
                        body = json.dumps(
                            {
                                "jsonrpc": "2.0",
                                "id": request["id"],
                                "result": {
                                    "version": "v1",
                                    "publicationId": request["params"]["publicationId"],
                                    "state": "unknown",
                                    "preparationId": None,
                                    "invocationId": None,
                                    "requestDigest": None,
                                    "directory"
                                    if method == "ai.workcell/transfer/directoryStatus"
                                    else "file": None,
                                },
                            }
                        ).encode()
                        self.send_response(200)
                        self.send_header("Content-Type", "application/json")
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                        return
                    restart = temp / "drop-operation-response.restart"
                    if method == "server/discover" and restart.exists():
                        restart_server()
                        restart.unlink()
                    preparation = temp / "drop-operation-response.preparation"
                    if (
                        method == "ai.workcell/execute"
                        and preparation.exists()
                        and json.loads(request_body)["params"]["preparationId"]
                        == preparation.read_text()
                    ):
                        request = json.loads(request_body)
                        with self.fault_lock:
                            self.execute_requests.append(
                                (
                                    request["id"],
                                    request["params"]["preparationId"],
                                    request["params"]["invocationId"],
                                )
                            )
                            count = temp / "drop-operation-response.count"
                            count.write_text(str(len(self.execute_requests)))
                    if (
                        temp / "drop-operation-response"
                    ).exists() and method == "ai.workcell/status":
                        self.send_error(503)
                        return
                    connection.request(self.command, self.path, request_body, headers)
                    response = connection.getresponse()
                    body = response.read(16 * 1024 * 1024 + 1)
                    if method:
                        if response.getheader("Content-Type", "").startswith(
                            "text/event-stream"
                        ):
                            messages = [
                                json.loads(line[5:])
                                for line in body.splitlines()
                                if line.startswith(b"data:")
                            ]
                            payload = next(
                                (message for message in messages if "id" in message), {}
                            )
                        else:
                            payload = json.loads(body)
                        result = payload.get("result", {})
                        params = json.loads(request_body).get("params", {})
                        with self.fault_lock:
                            preparation_id = result.get(
                                "preparationId", params.get("preparationId")
                            )
                            if preparation_id and result.get("state"):
                                self.operation_states[preparation_id] = result["state"]
                            if (
                                method == "ai.workcell/prepare"
                                and preparation_id
                                and "error" not in payload
                            ):
                                self.operation_states[preparation_id] = "prepared"
                                self.preparation_tools[preparation_id] = params["tool"]
                            if (
                                method == "ai.workcell/release"
                                and preparation_id
                                and result.get("released")
                            ):
                                self.operation_states.pop(preparation_id, None)
                                self.preparation_tools.pop(preparation_id, None)
                            if method == "server/discover":
                                pending = [result]
                                while pending:
                                    item = pending.pop()
                                    if isinstance(item, dict):
                                        if "maxLedgerBytes" in item:
                                            self.operation_limits.update(item)
                                        pending.extend(item.values())
                                    elif isinstance(item, list):
                                        pending.extend(item)
                            with (temp / "rpc-diagnostics").open("a") as trace:
                                trace.write(
                                    json.dumps(
                                        {
                                            "method": method,
                                            "tool": params.get("tool"),
                                            "preparationId": preparation_id,
                                            "result": result
                                            if method == "ai.workcell/release"
                                            else {"state": result.get("state")},
                                            "error": payload.get("error"),
                                        }
                                    )
                                    + "\n"
                                )
                            if (
                                payload.get("error", {}).get("data", {}).get("code")
                                == "quota_exceeded"
                            ):
                                counts = {
                                    state: list(self.operation_states.values()).count(
                                        state
                                    )
                                    for state in set(self.operation_states.values())
                                }
                                print(
                                    "Quota diagnostics:",
                                    json.dumps(
                                        {
                                            "method": method,
                                            "tool": params.get("tool"),
                                            "limits": self.operation_limits,
                                            "in_flight": self.rpc_active,
                                            "observed_operation_states": counts,
                                        }
                                    ),
                                    flush=True,
                                )
                            self.rpc_active.pop(rpc_key, None)
                    shorten = temp / "short-preparation-ttl"
                    if method == "ai.workcell/prepare" and shorten.exists():

                        def lapse_soon(payload):
                            result = payload.get("result", {})
                            if "expiresAtUnixMs" in result:
                                result["expiresAtUnixMs"] = int(
                                    time.time() * 1000
                                ) + int(shorten.read_text())
                                (temp / "short-preparation-expiry").write_text(
                                    str(result["expiresAtUnixMs"])
                                )
                                shorten.unlink()
                            return json.dumps(payload).encode()

                        with self.fault_lock:
                            if shorten.exists():
                                if response.getheader("Content-Type", "").startswith(
                                    "text/event-stream"
                                ):
                                    body = b"".join(
                                        b"data: "
                                        + lapse_soon(json.loads(line[5:]))
                                        + b"\n"
                                        if line.startswith(b"data:")
                                        else line
                                        for line in body.splitlines(keepends=True)
                                    )
                                else:
                                    body = lapse_soon(json.loads(body))
                    if (
                        method == "ai.workcell/execute"
                        and (temp / "drop-operation-response.progress").exists()
                    ):

                        def lose_progress(payload):
                            result = payload.get("result", {})
                            if result.get("state") == "completed":
                                result["progress"] = []
                                result["progressMetadata"]["firstRetainedSequence"] = (
                                    None
                                )
                                result["progressMetadata"]["gapBeforeFirst"] = True
                            return json.dumps(payload).encode()

                        if response.getheader("Content-Type", "").startswith(
                            "text/event-stream"
                        ):
                            body = b"".join(
                                b"data: " + lose_progress(json.loads(line[5:])) + b"\n"
                                if line.startswith(b"data:")
                                else line
                                for line in body.splitlines(keepends=True)
                            )
                        else:
                            body = lose_progress(json.loads(body))
                    if method in ("ai.workcell/cancel", "ai.workcell/status"):
                        if response.getheader("Content-Type", "").startswith(
                            "text/event-stream"
                        ):
                            messages = [
                                json.loads(line[5:])
                                for line in body.decode().splitlines()
                                if line.startswith("data:")
                            ]
                            payload = next(
                                (message for message in messages if "id" in message), {}
                            )
                        else:
                            payload = json.loads(body)
                        with self.fault_lock, (temp / "rpc-trace").open("a") as trace:
                            trace.write(
                                json.dumps(
                                    {"method": method, "result": payload.get("result")}
                                )
                                + "\n"
                            )
                    if (
                        self.path.startswith("/files?reviewed=v1&download=")
                        and body
                        and (temp / "drop-operation-response.corrupt").exists()
                    ):
                        body = bytes([body[0] ^ 1]) + body[1:]
                    if (
                        temp / "drop-operation-response"
                    ).exists() and method == "ai.workcell/execute":
                        if fault_mode == "http503":
                            self.send_error(503)
                        else:
                            self.close_connection = True
                            self.connection.shutdown(socket.SHUT_RDWR)
                        return
                    if response.status >= 400 and self.headers.get("Authorization"):
                        print(
                            "Authenticated upstream failure:",
                            method,
                            response.status,
                            body[:2000].decode(errors="replace"),
                            flush=True,
                        )
                    if len(body) > 16 * 1024 * 1024:
                        self.send_error(502)
                        return
                    self.send_response(response.status)
                    for k, v in response.getheaders():
                        if k.lower() not in (
                            "connection",
                            "transfer-encoding",
                            "content-length",
                        ):
                            self.send_header(k, v)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                finally:
                    if rpc_key is not None:
                        with self.fault_lock:
                            self.rpc_active.pop(rpc_key, None)
                    connection.close()

            do_POST = forward
            do_GET = forward

        proxy = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Proxy)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(leaf, leaf_key)
        proxy.socket = context.wrap_socket(proxy.socket, server_side=True)
        thread = threading.Thread(target=proxy.serve_forever)
        thread.start()

        class DenyEgress(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                pass

            def do_CONNECT(self):
                self.send_error(403, "fixture egress denied")

            do_GET = do_CONNECT

        egress = http.server.ThreadingHTTPServer(("127.0.0.1", 0), DenyEgress)
        egress_thread = threading.Thread(target=egress.serve_forever)
        egress_thread.start()
        try:
            args = [
                str(binary),
                str(root),
                "--transport",
                "http",
                "--port",
                str(port),
                "--http-token-file",
                str(token),
                "--allow-write",
                "--yolo",
                "--http-proxy",
                f"http://127.0.0.1:{egress.server_port}",
                "--snapshot-root",
                str(temp / "snapshots"),
            ]
            for group in ("files", "source_code", "web", "shell", "code"):
                args += ["--tool-group", group]
            for flag in (
                "server-id",
                "workspace-id",
                "workspace-generation",
                "root-project-id",
                "principal-id",
            ):
                args += ["--remote-" + flag, "integration-" + flag]
            server_env = {
                "PATH": os.environ["PATH"],
                "HOME": str(temp / "home"),
                "XDG_CONFIG_HOME": str(temp / "config"),
            }
            with (
                (temp / "server.log").open("w+") as log,
                contextlib.ExitStack() as servers,
            ):

                def start_server():
                    process = servers.enter_context(
                        child(args, env=server_env, stdout=log, stderr=log)
                    )
                    deadline = time.monotonic() + 30
                    while True:
                        if process.poll() is not None:
                            log.seek(0)
                            raise RuntimeError(
                                "Workcell startup failed: " + log.read()[-4000:]
                            )
                        try:
                            with socket.create_connection(
                                ("127.0.0.1", port), timeout=0.2
                            ):
                                return process
                        except OSError:
                            if time.monotonic() >= deadline:
                                raise TimeoutError("Workcell startup")
                            time.sleep(0.05)

                server = start_server()

                def restart_server():
                    nonlocal server
                    os.killpg(server.pid, signal.SIGKILL)
                    server.wait(timeout=5)
                    Proxy.rpc_active.clear()
                    Proxy.operation_states.clear()
                    Proxy.preparation_tools.clear()
                    server = start_server()

                env = os.environ.copy()
                # The registry dispatch fixture nests large debug-build futures.
                env.setdefault("RUST_MIN_STACK", str(16 * 1024 * 1024))
                env.update(
                    WORKCELL_TEST_ENDPOINT=f"https://127.0.0.1:{proxy.server_port}/mcp",
                    WORKCELL_TEST_TOKEN_FILE=str(token),
                    WORKCELL_TEST_ROOT=str(root),
                    WORKCELL_TEST_STATE=str(temp / "state"),
                    SSL_CERT_FILE=str(ca),
                    WORKCELL_TEST_RPC_TRACE=str(temp / "rpc-trace"),
                    WORKCELL_TEST_FAULT=str(temp / "drop-operation-response"),
                )
                command = [
                    "cargo",
                    "test",
                    "--locked",
                    "-p",
                    "caudra-workcell",
                    "--test",
                    "authenticated_local",
                ]
                with child(
                    [*command, "unsupported_server", "--", "--nocapture"],
                    cwd=repo,
                    env={**env, "WORKCELL_TEST_UNSUPPORTED": "1"},
                ) as tests:
                    assert tests.wait(timeout=600) == 0, (
                        "unsupported server was accepted"
                    )
                assert Proxy.mcp_methods == ["server/discover"], Proxy.mcp_methods
                args += [
                    "--tool-group",
                    "transfer",
                    "--transfer-root",
                    str(temp / "transfers"),
                ]
                change_root = args.index("--snapshot-root")
                change_args = args[change_root : change_root + 2]
                del args[change_root : change_root + 2]
                restart_server()
                with child(
                    [*command, "unrecorded_server", "--", "--nocapture"],
                    cwd=repo,
                    env={**env, "WORKCELL_TEST_UNRECORDED": "1"},
                ) as tests:
                    assert tests.wait(timeout=600) == 0, (
                        "a host without change records was refused"
                    )
                args[change_root:change_root] = change_args
                restart_server()
                metadata_root = temp / "metadata-root"
                metadata_root.mkdir(mode=0o700)
                args[1] = str(metadata_root)
                restart_server()
                with child(
                    [
                        *command,
                        os.environ.get("WORKCELL_TEST_METADATA_FILTER", "metadata_"),
                        "--",
                        "--nocapture",
                        "--test-threads=1",
                    ],
                    cwd=repo,
                    env={**env, "WORKCELL_TEST_METADATA_ROOT": str(metadata_root)},
                ) as tests:
                    metadata_status = tests.wait(timeout=600)
                args[1] = str(root)
                restart_server()
                test_filter = os.environ.get("WORKCELL_TEST_FILTER")
                selected = [test_filter] if test_filter else []
                with child(
                    [
                        *command,
                        *selected,
                        "--",
                        "--nocapture",
                        "--test-threads=1",
                        "--skip",
                        "unsupported_server",
                        "--skip",
                        "unrecorded_server",
                        "--skip",
                        "metadata_",
                    ],
                    cwd=repo,
                    env=env,
                ) as tests:
                    if tests.wait(timeout=600) != 0:
                        print(
                            "Fault execute requests:",
                            Proxy.execute_requests,
                            flush=True,
                        )
                        raise RuntimeError("authenticated local integration failed")
                assert metadata_status == 0, "metadata/Workbench integration failed"
                if os.environ.get("CAUDRA_TEST_BINARY"):
                    root = temp / "entrypoint-root"
                    root.mkdir(mode=0o700)
                    initialize_fixture_root(root, temp / "home")
                    args[1] = str(root)
                    restart_server()
                    caudra = str(
                        Path(os.environ["CAUDRA_TEST_BINARY"]).resolve(strict=True)
                    )
                    local = temp / "client"
                    local.mkdir()
                    isolated = {
                        "PATH": os.environ["PATH"],
                        "HOME": str(temp / "home"),
                        "SSL_CERT_FILE": str(ca),
                        "NO_COLOR": "1",
                        "XDG_CONFIG_HOME": str(temp / "config"),
                        "XDG_STATE_HOME": str(temp / "client-state"),
                        "XDG_DATA_HOME": str(temp / "client-data"),
                        "XDG_CACHE_HOME": str(temp / "client-cache"),
                        "ANTHROPIC_API_KEY": "fixture-not-a-real-key",
                        "ANTHROPIC_BASE_URL": f"https://127.0.0.1:{proxy.server_port}",
                        "HTTP_PROXY": "http://127.0.0.1:9",
                        "HTTPS_PROXY": "http://127.0.0.1:9",
                        "ALL_PROXY": "http://127.0.0.1:9",
                        "NO_PROXY": "127.0.0.1,localhost",
                    }
                    for app in ("caudra", "caudra-debug"):
                        config = temp / "config" / app
                        config.mkdir(mode=0o700, exist_ok=True)
                        (config / "permissions.toml").write_text(
                            'default = "allow"\n[file_index]\nallow = ["*"]\n'
                        )
                        (config / "caudra.toml").write_text(
                            "[experimental]\nremote_workcell = true\n"
                        )

                    def run_cli(arguments, stdin=""):
                        with child(
                            [caudra, *arguments],
                            cwd=local,
                            env=isolated,
                            stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE,
                        ) as process:
                            stdout, stderr = process.communicate(
                                stdin.encode(), timeout=45
                            )
                            assert len(stdout) + len(stderr) < 4 * 1024 * 1024
                            return process.returncode, stdout.decode(), stderr.decode()

                    code, _, error = run_cli(
                        ["auth", "workcell", "set", "integration", "--stdin"],
                        token.read_text(),
                    )
                    assert code == 0, error
                    remote = [
                        "--no-plugins",
                        "--model",
                        "anthropic/claude-sonnet-4-6",
                        "--workcell-endpoint",
                        env["WORKCELL_TEST_ENDPOINT"],
                        "--workcell-cwd",
                        ".",
                        "--workcell-credential-ref",
                        "credential:integration",
                    ]
                    checks = [
                        (
                            "remote status controller",
                            ["remote", "status"],
                            "",
                            "pending operations: 0",
                        ),
                        (
                            "remote reconcile controller",
                            ["remote", "reconcile"],
                            "",
                            "No mutation resent",
                        ),
                        (
                            "SDK remote status",
                            [
                                "--print",
                                "--input-format",
                                "stream-json",
                                "--output-format",
                                "stream-json",
                            ],
                            json.dumps(
                                {
                                    "type": "user",
                                    "message": {
                                        "role": "user",
                                        "content": "/remote status",
                                    },
                                }
                            )
                            + "\n",
                            "pending operations: 0",
                        ),
                        (
                            "SDK parent navigation",
                            [
                                "--print",
                                "--input-format",
                                "stream-json",
                                "--output-format",
                                "stream-json",
                            ],
                            "".join(
                                json.dumps(
                                    {
                                        "type": "user",
                                        "message": {"role": "user", "content": command},
                                    }
                                )
                                + "\n"
                                for command in [
                                    "/cd nested",
                                    "/cd ..",
                                    "/cd nested",
                                    "/cd ../nested",
                                ]
                            ),
                            '"cwd":"."',
                        ),
                        (
                            "startup prompt",
                            ["prompt"],
                            "",
                            "Remote integration instruction sentinel",
                        ),
                        ("skills discovery", ["skills", "--names"], "", "fixture"),
                        ("skill body", ["skills", "fixture"], "", "Fixture skill body"),
                        (
                            "root index dispatch",
                            ["--yolo", "--allowed-tools", "file_index", "index", "."],
                            "",
                            "fixture.txt",
                        ),
                        (
                            "print zero-turn startup",
                            [
                                "--print",
                                "--prompt",
                                "fixture",
                                "--max-turns",
                                "0",
                                "--output-format",
                                "json",
                            ],
                            "",
                            '"num_turns":0',
                        ),
                        (
                            "SDK direct command",
                            [
                                "--print",
                                "--yolo",
                                "--input-format",
                                "stream-json",
                                "--output-format",
                                "stream-json",
                            ],
                            json.dumps(
                                {
                                    "type": "user",
                                    "message": {"role": "user", "content": "!pwd"},
                                }
                            )
                            + "\n",
                            '"num_turns":0',
                        ),
                        (
                            "ACP initialize",
                            ["acp"],
                            json.dumps(
                                {
                                    "jsonrpc": "2.0",
                                    "id": 1,
                                    "method": "initialize",
                                    "params": {
                                        "protocolVersion": 1,
                                        "clientCapabilities": {},
                                        "clientInfo": {
                                            "name": "fixture",
                                            "version": "1",
                                        },
                                    },
                                }
                            )
                            + "\n",
                            '"protocolVersion":1',
                        ),
                    ]
                    failures = []
                    for label, arguments, stdin, expected in checks:
                        provider_count = len(Proxy.provider_requests)
                        try:
                            code, output, error = run_cli([*remote, *arguments], stdin)
                        except subprocess.TimeoutExpired:
                            failures.append(label)
                            print(
                                "FAIL", label, "bounded 45-second timeout", flush=True
                            )
                            continue
                        sdk_ok = label != "SDK direct command" or any(
                            item.get("type") == "result"
                            and not item.get("is_error")
                            and str(root) in item.get("result", "")
                            for item in (
                                json.loads(line)
                                for line in output.splitlines()
                                if line.startswith("{")
                            )
                        )
                        if label == "SDK parent navigation":
                            sdk_ok = "cwd_error" not in output
                        if (
                            code == 0
                            and expected in output
                            and sdk_ok
                            and len(Proxy.provider_requests) == provider_count
                        ):
                            print("PASS", label, flush=True)
                        else:
                            failures.append(label)
                            print(
                                "FAIL",
                                label,
                                "exit",
                                code,
                                (output + error)[-2000:],
                                flush=True,
                            )
                    for label, arguments, expected in [
                        (
                            "local allows cannot authorize remote index",
                            ["--allowed-tools", "file_index", "index", "."],
                            "Permission denied",
                        ),
                        (
                            "disabled index stays disabled under yolo",
                            [
                                "--yolo",
                                "--disallowed-tools",
                                "file_index",
                                "index",
                                ".",
                            ],
                            "index is disabled",
                        ),
                    ]:
                        code, output, error = run_cli([*remote, *arguments])
                        assert code != 0 and expected in output + error, (
                            label,
                            code,
                            output,
                            error,
                        )
                        print("PASS", label, flush=True)
                    for app in ("caudra", "caudra-debug"):
                        (temp / "config" / app / "permissions.toml").write_text(
                            "[file_index]\ndeny = true\n"
                        )
                    code, output, error = run_cli([*remote, "--yolo", "index", "."])
                    assert code != 0 and "Permission denied" in output + error, (
                        code,
                        output,
                        error,
                    )
                    print("PASS explicit index deny overrides yolo", flush=True)
                    before = len(Proxy.provider_requests)
                    code, output, error = run_cli(
                        [
                            *remote,
                            "--print",
                            "--prompt",
                            "fixture",
                            "--max-turns",
                            "1",
                            "--output-format",
                            "json",
                        ]
                    )
                    assert code == 0 and "Synthetic provider sentinel." in output, (
                        code,
                        output,
                        error,
                    )
                    assert len(Proxy.provider_requests) == before + 1
                    assert '"num_turns":1' in output
                    print("PASS print synthetic one-turn provider", flush=True)
                    if failures:
                        raise RuntimeError(
                            "entrypoint checks failed: " + ", ".join(failures)
                        )
        finally:
            egress.shutdown()
            egress.server_close()
            egress_thread.join(timeout=5)
            proxy.shutdown()
            proxy.server_close()
            thread.join(timeout=5)


if __name__ == "__main__":
    main()
