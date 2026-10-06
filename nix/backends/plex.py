# Plex Media Server, as the suite needs to be able to question it.
#
# An unclaimed server answers local requests without an account, which is what makes this
# usable in a sandbox with no route to plex.tv. It shows only its side effects - there is
# no way to ask it what it was sent - but it rejects anything malformed, and that is the
# half a stub cannot do.

import json
from typing import Required, TypedDict, final, override

# Plex's own numbering for what a library row is. Passed as `type=` to filter a section
# down to one kind, which is also the cheapest way to watch a scan finish.
MOVIE = 1
SHOW = 2
EPISODE = 4
TRACK = 10


# What the suite reads of Plex's answers, which is far less than they hold. Every one
# arrives wrapped in a `MediaContainer`; these are what is inside.


class Stream(TypedDict, total=False):
    id: Required[int]
    # 1 video, 2 audio, 3 subtitle.
    streamType: Required[int]
    title: str
    selected: bool
    # Only on a stream in a file of its own, which is where it is fetched from.
    key: str


class Part(TypedDict):
    id: int
    Stream: list[Stream]


class Media(TypedDict):
    Part: list[Part]


# How Plex numbers the kinds of stream the suite names.
STREAM_TYPES = {"audio": 2, "subtitle": 3}


class Metadata(TypedDict, total=False):
    """One library row. Which of the rest it carries depends on what kind of row it is."""

    ratingKey: Required[str]
    title: Required[str]
    grandparentTitle: str
    parentTitle: str
    parentIndex: int
    index: int
    # Milliseconds in, and only there once something has been played part of the way.
    viewOffset: int
    # Only there once something has been watched to the end.
    viewCount: int
    Media: list[Media]


class Directory(TypedDict):
    """One library section."""

    title: str
    key: str


class Container(TypedDict, total=False):
    Metadata: list[Metadata]
    Directory: list[Directory]


@final
class Server(PlexCast):
    """A real server, so everything it is asked can disagree with us."""

    real = True
    base = "http://127.0.0.1:32400"

    # Enough of a client identity to be answered. An unclaimed server does not check the
    # token, so the same word does for both.
    headers = (
        "-H 'Accept: application/json' "
        "-H 'X-Plex-Client-Identifier: suite' "
        "-H 'X-Plex-Product: suite'"
    )

    def __init__(self, machine: BaseMachine) -> None:
        super().__init__(machine)
        self.sections: dict[str, str] = {}

    # --- asking -----------------------------------------------------------------

    def raw(self, path: str, method: str = "GET") -> str:
        return self.machine.succeed(
            f"curl -s -X {method} {self.headers} '{self.base}{path}'"
        )

    def get(self, path: str, patience: int = 12) -> Container:
        """A container, once the server is willing to answer with one.

        A server that is still coming up replies with an error page, an XML apology or
        nothing at all, and does so for a minute or two after the port opens. None of
        those are worth failing a test over, so an unreadable answer is retried; one that
        never becomes readable is reported with the body that was actually sent, which is
        the only way to tell "still starting" from "asked for the wrong thing".
        """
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
        """The one file behind an item, which is where Plex keeps its streams."""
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

    # --- bringing it up ---------------------------------------------------------

    @override
    def boot(self) -> None:
        self.machine.wait_for_unit("plex.service")
        self.machine.wait_for_open_port(32400, timeout=180)

    @override
    def config(self) -> dict[str, object]:
        return {
            "client_id": "11111111-2222-3333-4444-555555555555",
            "plex": {
                "token": "unclaimed",
                "server_id": "local",
                "server_uri": self.base,
                "server_token": "unclaimed",
            },
        }

    @override
    def prepare(self) -> None:
        """Make a library of each kind and wait for the scanner to find everything.

        A fresh server refuses writes while it comes up, and in more than one way: 503
        "running database migrations", then 400 "still starting up". Retried until the
        section exists rather than matched on the excuse.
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
                # Read back as text rather than as a container: this runs while the server
                # is at its least willing to answer in any particular shape, and all that
                # is being asked is whether the name is there yet.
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

        # The scan is what actually takes the time, and a section that exists with nothing
        # in it yet would fail every assertion below for the wrong reason.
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

    # --- finding things ---------------------------------------------------------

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
        # The whole show, which Plex builds as the play queue when asked properly.
        show = FIXTURE["show"]
        return show["total"], show["before"]

    # --- reading back what it thinks happened -----------------------------------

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
        # Plex remembers a pick per file, and the pick is what the player is handed.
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
        """The server's own copy of the play queue, item ids in the order it holds them.

        Plex builds the queue itself and names it on the timeline, so the player's
        timeline says which queue to go and read.
        """
        line = self.await_timeline("playQueueID", kind)
        queue = self.get(f"/playQueues/{line['playQueueID']}")
        return [item["ratingKey"] for item in queue.get("Metadata", [])]
