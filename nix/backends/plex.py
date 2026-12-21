import json
from typing import Required, TypedDict, final, override

MOVIE = 1
SHOW = 2
EPISODE = 4
TRACK = 10


class Stream(TypedDict, total=False):
    id: Required[int]
    streamType: Required[int]
    title: str
    selected: bool
    key: str


class Part(TypedDict):
    id: int
    Stream: list[Stream]


class Media(TypedDict):
    Part: list[Part]


STREAM_TYPES = {"audio": 2, "subtitle": 3}


class Metadata(TypedDict, total=False):
    ratingKey: Required[str]
    title: Required[str]
    grandparentTitle: str
    parentTitle: str
    parentIndex: int
    index: int
    viewOffset: int
    viewCount: int
    Media: list[Media]


class Directory(TypedDict):
    title: str
    key: str


class Container(TypedDict, total=False):
    machineIdentifier: str
    Metadata: list[Metadata]
    Directory: list[Directory]


@final
class Server(PlexCast):
    real = True
    base = "http://127.0.0.1:32400"

    # An unclaimed server answers without checking a token, so the same word does for
    # client and server.
    headers = (
        "-H 'Accept: application/json' "
        "-H 'X-Plex-Client-Identifier: suite' "
        "-H 'X-Plex-Product: suite'"
    )

    def __init__(self, machine: BaseMachine) -> None:
        super().__init__(machine)
        self.sections: dict[str, str] = {}

    def raw(self, path: str, method: str = "GET") -> str:
        return self.machine.succeed(
            f"curl -s -X {method} {self.headers} '{self.base}{path}'"
        )

    def get(self, path: str, patience: int = 12) -> Container:
        for attempt in range(patience):
            body = self.raw(path)
            try:
                return cast(Container, json.loads(body)["MediaContainer"])
            except (json.JSONDecodeError, KeyError, TypeError):
                if attempt + 1 == patience:
                    raise Exception(
                        f"GET {path} never answered with a container: {body[:300]}"
                    )
                self.machine.sleep(5)
        raise Exception(f"GET {path} was never asked")

    def metadata(self, item: str) -> Metadata:
        return self.get(f"/library/metadata/{item}").get("Metadata", [])[0]

    def part(self, item: str) -> Part:
        media = self.metadata(item).get("Media")
        assert media, f"plex holds no file for {item}"
        return media[0]["Part"][0]

    def streams(self, item: str, kind: str) -> list[Stream]:
        return [
            stream
            for stream in self.part(item)["Stream"]
            if stream["streamType"] == STREAM_TYPES[kind]
        ]

    def items(self, section: str, kind: int) -> list[Metadata]:
        return self.get(f"/library/sections/{section}/all?type={kind}").get(
            "Metadata", []
        )

    @override
    def boot(self) -> None:
        self.machine.wait_for_unit("plex.service")
        self.machine.wait_for_open_port(32400, timeout=180)

    @override
    def config(self) -> dict[str, object]:
        server_id = self.get("/identity").get("machineIdentifier")
        assert server_id, "Plex did not return its machine identifier"
        return {
            "client_id": "11111111-2222-3333-4444-555555555555",
            "plex": {
                "token": "unclaimed",
                "server_id": server_id,
                "server_uri": self.base,
                "server_token": "unclaimed",
            },
        }

    @override
    def prepare(self) -> None:
        """A fresh server refuses writes while it comes up, in more than one way, so
        the create is retried until the section exists rather than matched on the
        excuse.
        """
        wanted = [
            ("Films", "movie", "tv.plex.agents.movie", "Plex Movie", PATHS["movies"]),
            (
                "Shows",
                "show",
                "tv.plex.agents.series",
                "Plex TV Series",
                PATHS["shows"],
            ),
            ("Music", "artist", "tv.plex.agents.music", "Plex Music", PATHS["music"]),
        ]

        for name, kind, agent, scanner, location in wanted:
            create = (
                f"curl -s {self.headers} -X POST '{self.base}/library/sections"
                f"?name={name}&type={kind}&agent={agent}"
                f"&scanner={scanner.replace(' ', '%20')}&language=en-US"
                f"&location={location.replace('/', '%2F')}'"
            )
            answer = ""
            for _ in range(60):
                answer = self.machine.succeed(create)
                if name in self.raw("/library/sections"):
                    break
                self.machine.sleep(5)
            else:
                raise Exception(
                    f"plex never accepted a {name} library; last answer: {answer[:300]}"
                )

        self.sections = {
            section["title"]: section["key"]
            for section in self.get("/library/sections").get("Directory", [])
        }

        for name, kind, expected in [
            ("Films", MOVIE, FIXTURE["films"]),
            ("Shows", EPISODE, FIXTURE["show"]["total"]),
            ("Music", TRACK, FIXTURE["album"]["total"]),
        ]:
            section = self.sections[name]
            found = 0
            for _ in range(60):
                found = len(self.items(section, kind))
                if found >= expected:
                    break
                self.machine.sleep(5)
            else:
                raise Exception(f"{name} only ever held {found} of {expected} items")

    @override
    def film(self, title: str) -> str:
        for item in self.items(self.sections["Films"], MOVIE):
            if item["title"] == title:
                return item["ratingKey"]
        raise Exception(f"no film called {title}")

    @override
    def episode(self, show: str, season: int, number: int) -> str:
        for item in self.items(self.sections["Shows"], EPISODE):
            if (
                item.get("grandparentTitle") == show
                and item.get("parentIndex") == season
                and item.get("index") == number
            ):
                return item["ratingKey"]
        raise Exception(f"no {show} s{season}e{number}")

    @override
    def track(self, artist: str, album: str, number: int) -> str:
        for item in self.items(self.sections["Music"], TRACK):
            if (
                item.get("grandparentTitle") == artist
                and item.get("parentTitle") == album
                and item.get("index") == number
            ):
                return item["ratingKey"]
        raise Exception(f"no {artist} / {album} track {number}")

    @override
    def stream(self, item: str, kind: str, title: str) -> str:
        streams = self.streams(item, kind)
        for stream in streams:
            if stream.get("title") == title:
                return str(stream["id"])
        raise Exception(f"no {kind} {title} among {streams}")

    @override
    def episode_queue(self) -> tuple[int, int]:
        show = FIXTURE["show"]
        return show["total"], show["before"]

    @override
    def position(self, item: str) -> int | None:
        return self.metadata(item).get("viewOffset")

    @override
    def played(self, item: str) -> bool:
        return self.metadata(item).get("viewCount", 0) > 0

    @override
    def chosen(self, item: str, kind: str) -> str | None:
        for stream in self.streams(item, kind):
            if stream.get("selected"):
                return str(stream["id"])
        return None

    @override
    def prefer_subtitles(self, items: list[str]) -> None:
        for item in items:
            files = [s for s in self.streams(item, "subtitle") if s.get("key")]
            assert files, f"plex found no subtitle file beside {item}"
            part = self.part(item)["id"]
            self.raw(
                f"/library/parts/{part}?subtitleStreamID={files[0]['id']}&allParts=1",
                "PUT",
            )

    @override
    def await_queue(self, kind: str, item: str) -> list[str]:
        line = self.await_timeline("playQueueID", kind)
        queue = self.get(f"/playQueues/{line['playQueueID']}")
        return [item["ratingKey"] for item in queue.get("Metadata", [])]
