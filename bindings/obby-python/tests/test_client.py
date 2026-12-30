"""The built wheel, as a host uses it. `make python` runs it, and mypy checks it against the stub."""

from __future__ import annotations

import unittest
from typing import TYPE_CHECKING, cast

import obby_client
from obby_client import Client, decrypt_file

if TYPE_CHECKING:
    from obby_client import Command, Config, SavedKeys

NOW = (0, 1_788_688_800_123)


def registered() -> Client:
    config: Config = {"nick": "me"}
    client = Client(config)
    client.handle_connected(True, *NOW)
    client.handle_bytes(b":s 001 me :Welcome\r\n:me!u@h JOIN #obby\r\n", *NOW)
    while client.poll_transmit() is not None:
        pass
    return client


class TheWheel(unittest.TestCase):
    def test_a_command_becomes_a_line_and_a_line_becomes_an_event(self) -> None:
        client = registered()
        self.assertIn("registered", [event["type"] for event in client.poll_events()])
        client.send({"type": "send", "id": 1, "target": "#obby", "text": "hello"}, *NOW)
        self.assertEqual(client.poll_transmit(), b"PRIVMSG #obby hello\r\n")
        with self.assertRaises(ValueError):
            client.send(cast("Command", {"type": "part"}), *NOW)

    def test_the_key_of_a_message_asks_for_the_page_before_it(self) -> None:
        client = registered()
        client.handle_bytes(b":bob!u@h PRIVMSG me :one\r\n:bob!u@h PRIVMSG me :two\r\n", *NOW)
        (newest,) = client.messages("bob", limit=1)
        (older,) = client.messages("bob", before=newest["key"], limit=1)
        self.assertEqual([older["text"], newest["text"]], ["one", "two"])

    def test_a_file_opens_with_the_key_it_was_sealed_with(self) -> None:
        client = registered()
        client.seed_random(bytes(32))
        sealed = client.encrypt_file(b"a photo")
        self.assertEqual(decrypt_file(sealed["upload"], sealed["key"], sealed["nonce"]), b"a photo")

    def test_keys_that_cannot_be_read_are_reported(self) -> None:
        client = registered()
        client.load_keys(cast("SavedKeys", "damaged"))
        self.assertIn("keys_rejected", [event["type"] for event in client.poll_events()])

    def test_the_package_has_a_version(self) -> None:
        self.assertRegex(obby_client.__version__, r"^\d+\.\d+\.\d+")


if __name__ == "__main__":
    unittest.main()
