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
        return "1"

    @override
    def reports(self) -> list[dict[str, str]] | None:
        written = self.machine.succeed(f"cat {RECORD}").splitlines()
        return [cast(dict[str, str], json.loads(line)) for line in written]
