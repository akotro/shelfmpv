# The stub, behind the same interface the real backends answer.
#
# It declares itself unreal, which is not modesty: the suite reads that flag and skips
# every subtest that would ask a server whether we got a request right. A stub answers
# `200` to anything, so a passing assertion against it says only that we sent what we
# decided to send. What it can still show is that the player works - and it can show that
# without an unfree package or a scanner.

import json
from typing import final, override


@final
class Server(PlexCast):
    real = False
    base = "http://127.0.0.1:32400"

    @override
    def boot(self) -> None:
        self.machine.wait_for_unit("stub-plex.service")
        self.machine.wait_for_open_port(32400)

    @override
    def config(self) -> dict[str, object]:
        return {
            "client_id": "11111111-2222-3333-4444-555555555555",
            "plex": {
                "token": "stub-token",
                "server_id": "stub-server",
                "server_uri": self.base,
                "server_token": "stub-token",
            },
        }

    @override
    def film(self, title: str) -> str:
        # The stub holds exactly one item and answers for it under any name, so there is
        # nothing to look up.
        return "1"

    @override
    def reports(self) -> list[dict[str, str]] | None:
        written = self.machine.succeed(f"cat {RECORD}").splitlines()
        # The stub records a timeline's query string, so every value in it is a string.
        return [cast(dict[str, str], json.loads(line)) for line in written]
