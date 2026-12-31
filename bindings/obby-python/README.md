# obby-client

**Write the interface. This handles IRC.**

This is an IRCv3 engine for Python, written in Rust. It speaks the protocol, logs in, and keeps the
channels, members and messages, so you can start with the part that people see.

```sh
pip install obby-client
```

## A whole client

This program joins a channel, prints what people say, and connects again when the connection is lost.

```python
import contextlib
import os
import socket
import ssl
import time

from obby_client import Client

HOST, PORT = "irc.example.org", 6697


def now():
    return time.monotonic_ns() // 1_000_000, time.time_ns() // 1_000_000


def talk(irc):
    """One connection, until it ends."""
    tls = ssl.create_default_context()
    with tls.wrap_socket(socket.create_connection((HOST, PORT)), server_hostname=HOST) as sock:
        irc.seed_random(os.urandom(32))
        irc.handle_connected(True, *now())
        while True:
            for event in irc.poll_events():
                if event["type"] == "registered":
                    irc.send({"type": "join", "channel": "#obby"}, *now())
                elif event["type"] == "model_changed":
                    change = event["change"]
                    if change["type"] == "message_added":
                        message = change["message"]
                        print(f"{change['target']} <{message['sender']}> {message['text']}")
                elif event["type"] == "link_dead":
                    return
            sock.settimeout(None)
            while (line := irc.poll_transmit()) is not None:
                # when a write fails, what the server said before it hung up still waits to be read
                with contextlib.suppress(OSError):
                    sock.sendall(line)

            due = irc.poll_timeout()
            if due is not None:
                sock.settimeout(max(1, due - now()[0]) / 1000)
            try:
                data = sock.recv(8192)
                if not data:
                    return
                irc.handle_bytes(data, *now())
            except socket.timeout:
                pass
            irc.tick(*now())


irc = Client({"nick": "mynick"})
waits = [0]
while waits:  # it stays empty when there is nothing to retry, such as after a refused login
    time.sleep(waits[0] / 1000)
    try:
        talk(irc)
    except OSError as error:
        print(error)
    irc.handle_disconnected()
    waits = [event["after_ms"] for event in irc.poll_events() if event["type"] == "reconnect_after"]
```

Every event and command is a dict. The package has a type for each one, so mypy and your editor know
its fields. Import the types under `if TYPE_CHECKING:`, because they are not there when your program
runs.

Read what you want to show at any time: `state()`, `targets()`, `members(channel)`, `messages(chat)`
and `person(nick)`.

## Build from source

Run `make python` in a checkout of <https://github.com/obbyworld/obby-client>. It writes the wheel to
`target/python`.
