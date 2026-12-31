"""Run the full example of every README against a server that hangs up.

`make examples` runs this. The server closes the first connection without a word, cuts the second
one after a message, and keeps the third. So an example only prints both messages when it connects,
reads, writes, waits and connects again.
"""

import contextlib
import itertools
import os
import pathlib
import re
import signal
import socket
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading

from websockets.exceptions import ConnectionClosed
from websockets.sync.server import serve as serve_websocket

ROOT = pathlib.Path(__file__).resolve().parent.parent
DEADLINE_SECS = 180
# what a static library needs from the system, as the C README says
SYSTEM_LIBRARIES = {
    "darwin": ["-framework", "CoreFoundation", "-framework", "Security"],
    "linux": ["-lpthread", "-ldl", "-lm"],
}


def full_example(readme: str, language: str) -> str:
    blocks = re.findall(rf"^```{language}\n(.*?)^```$", (ROOT / readme).read_text(), re.M | re.S)
    assert len(blocks) == 1, f"{readme} has {len(blocks)} examples in {language}, and needs one"
    return blocks[0]


def run_server_side(connection: int, lines, say) -> None:
    """What the server does with one connection: `lines` come in, and `say` writes one."""
    if connection == 1:
        return
    for line in lines:
        if line.startswith("CAP LS"):
            say(":s CAP * LS :")
        elif line == "CAP END":
            say(":s 001 mynick :Welcome")
        elif line == "JOIN #obby":
            say(":mynick!u@h JOIN #obby")
            say(f":bob!u@h PRIVMSG #obby :this is connection {connection}")
            if connection == 2:
                return


def start_tcp_server(tls: ssl.SSLContext | None) -> int:
    connections = itertools.count(1)

    class Handler(socketserver.StreamRequestHandler):
        def handle(self) -> None:
            lines = (line.decode().rstrip("\r\n") for line in self.rfile)
            try:
                run_server_side(
                    next(connections),
                    lines,
                    lambda line: self.wfile.write(f"{line}\r\n".encode()),
                )
                # a close with unread bytes is a reset, and that throws away what we said last
                self.connection.shutdown(socket.SHUT_WR)
                while self.connection.recv(4096):
                    pass
            except OSError:
                pass  # the example went away first

    class Server(socketserver.ThreadingTCPServer):
        daemon_threads = True

        def get_request(self):
            connection, address = super().get_request()
            return (tls.wrap_socket(connection, server_side=True) if tls else connection), address

    server = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_address[1]


def start_websocket_server(tls: ssl.SSLContext) -> int:
    connections = itertools.count(1)

    def handle(socket) -> None:
        lines = (line if isinstance(line, str) else line.decode() for line in socket)
        try:
            run_server_side(next(connections), lines, socket.send)
        except ConnectionClosed:
            pass  # the example went away first

    server = serve_websocket(handle, "127.0.0.1", 0, ssl=tls)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.socket.getsockname()[1]


def check(name: str, command: list[str], cwd: pathlib.Path, env: dict[str, str]) -> None:
    """Run an example until it printed the message of both connections."""
    example = subprocess.Popen(
        command,
        cwd=cwd,
        env=os.environ | env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        start_new_session=True,
    )

    # uv and Dart start the example in a process of its own, which holds our pipe open
    def stop() -> None:
        with contextlib.suppress(ProcessLookupError, PermissionError):
            os.killpg(example.pid, signal.SIGKILL)

    timer = threading.Timer(DEADLINE_SECS, stop)
    timer.start()
    printed = ""
    for line in example.stdout:
        printed += line
        if "this is connection 3" in line:
            break
    timer.cancel()
    stop()
    example.wait()
    if "this is connection 2" not in printed or "this is connection 3" not in printed:
        sys.exit(f"the {name} example did not get through a lost connection, exit code {example.returncode}:\n{printed}")
    print(f"the {name} example works")


def main() -> None:
    with tempfile.TemporaryDirectory() as folder:
        work = pathlib.Path(folder)
        cert, key = work / "cert.pem", work / "key.pem"
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1"]
            + ["-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost"]
            + ["-addext", "extendedKeyUsage=serverAuth"]
            + ["-keyout", key, "-out", cert],
            check=True,
            capture_output=True,
        )
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert, key)

        def write(file: pathlib.Path, readme: str, language: str, port: int) -> str:
            code = full_example(readme, language)
            code = code.replace("irc.example.org:6667", f"localhost:{port}")
            code = code.replace("wss://irc.example.org", f"wss://localhost:{port}")
            code = re.sub(
                r"([\"'])irc\.example\.org\1, (\"?)66[69]7\2", rf"\1localhost\1, \g<2>{port}\2", code
            )
            assert "irc.example.org" not in code, f"{readme} names a server we do not replace"
            file.write_text(code)
            return str(file)

        built = ROOT / "target/debug"
        (work / "src").mkdir()
        write(work / "src/main.rs", "README.md", "rust", start_tcp_server(None))
        (work / "Cargo.toml").write_text(
            '[package]\nname = "readme"\nedition = "2024"\n[dependencies]\n'
            f"obby-client.path = '{ROOT}/crates/obby-client'\n"
        )
        subprocess.run(["cargo", "build", "--quiet", "--target-dir", work / "target"], cwd=work, check=True)
        check("Rust", [str(work / "target/debug/readme")], work, {})

        source = write(work / "client.c", "bindings/obby-ffi/README.md", "c", start_tcp_server(None))
        subprocess.run(
            ["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", f"-I{ROOT}/bindings/obby-ffi/include"]
            + [source, f"{built}/libobby_ffi.a", *SYSTEM_LIBRARIES[sys.platform], "-o", work / "c"],
            check=True,
        )
        check("C", [str(work / "c")], work, {})

        source = write(work / "client.py", "bindings/obby-python/README.md", "python", start_tcp_server(tls))
        wheel = next((ROOT / "target/python").glob("*.whl"))
        run = ["uv", "run", "--quiet", "--no-project", "--isolated", "--with", str(wheel)]
        check("Python", [*run, "python", "-u", source], work, {"SSL_CERT_FILE": str(cert)})

        (work / "node_modules").mkdir()
        (work / "node_modules/obby-client").symlink_to(ROOT / "bindings/obby-wasm/pkg")
        source = write(work / "client.ts", "bindings/obby-wasm/README.md", "ts", start_websocket_server(tls))
        subprocess.run(
            ["npx", "--yes", "-p", "typescript@5", "tsc", "--strict", "--noEmit", "--target", "es2022"]
            + ["--lib", "esnext,dom", "--module", "es2022", "--moduleResolution", "bundler", source],
            cwd=work,
            check=True,
        )
        check("TypeScript", ["bun", "run", source], work, {"NODE_EXTRA_CA_CERTS": str(cert)})

        # inside the package, so the example uses the engine that `make dart` built
        dart = ROOT / "bindings/obby-dart"
        source = write(
            dart / ".dart_tool/readme.dart", "bindings/obby-dart/README.md", "dart", start_tcp_server(tls)
        )
        check("Dart", ["dart", f"--root-certs-file={cert}", "run", source], dart, {})


main()
