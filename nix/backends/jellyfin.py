# Jellyfin, as the suite needs to be able to question it - and to be a controller of it.
#
# A fresh server is walked through the same first-run wizard a person would click
# through, which is all it takes: Jellyfin has no account service to reach, so a VM with
# no network is a complete one.
#
# It is also how plexmpv is told what to play. A Jellyfin controller never talks to the
# player; it asks the server, and the server passes the command on over the socket
# plexmpv holds open. Driving it that way is the only way to exercise that path at all,
# so the suite's "play this" becomes a request to the server naming plexmpv's session.

import json
import re
import shlex
from typing import ClassVar, Required, TypedDict, final, override

# Who the suite is while it asks, and who plexmpv is. Two sign-ins rather than one shared
# token, because Jellyfin files a token under the device that last used it: a token passed
# between two devices keeps moving its session from one to the other.
SUITE = "suite"
PLAYER = "11111111-2222-3333-4444-555555555555"
USER = "suite"
PASSWORD = "suite"

# Jellyfin counts time in ticks: a ten-millionth of a second.
TICKS = 10_000_000


# What the suite reads of Jellyfin's answers, which is far less than they hold.


class Item(TypedDict, total=False):
    """One library item. Which of the rest it carries depends on what kind it is."""

    Id: Required[str]
    Name: Required[str]
    SeriesName: str
    ParentIndexNumber: int
    IndexNumber: int
    AlbumArtist: str
    Album: str


class Items(TypedDict):
    Items: list[Item]


class Queued(TypedDict):
    Id: str


class Session(TypedDict, total=False):
    """A device signed in and seen lately. What it can do is only there once it says."""

    Id: Required[str]
    PlayableMediaTypes: list[str]
    SupportedCommands: list[str]
    NowPlayingQueue: list[Queued]


class UserData(TypedDict, total=False):
    PlaybackPositionTicks: int


class User(TypedDict):
    Id: str


class SignedIn(TypedDict):
    AccessToken: str
    User: User


class PublicInfo(TypedDict):
    Id: str
    ServerName: str


def named(name: str | None, title: str) -> bool:
    """Whether a name is the title, as Plex reads it or as Jellyfin does.

    The library is laid out as `Title (Year)`, the one naming both servers accept. Plex
    reads the year off; Jellyfin, with nowhere to look the title up, keeps the folder's
    name whole.
    """
    return (
        name == title
        or re.fullmatch(re.escape(title) + r" \(\d{4}\)", name or "") is not None
    )


@final
class Server(Backend):
    """A real server, so everything it is asked can disagree with us."""

    real = True
    base = "http://127.0.0.1:8096"

    def __init__(self, machine: BaseMachine) -> None:
        super().__init__(machine)
        self.token: str = ""
        self.user: str = ""

    # --- asking -----------------------------------------------------------------

    def authorization(self, device: str, token: str = "") -> str:
        header = (
            f'MediaBrowser Client="{SUITE}", Device="{device}", '
            f'DeviceId="{device}", Version="1"'
        )
        return header + (f', Token="{token}"' if token else "")

    def request(
        self,
        method: str,
        path: str,
        body: dict[str, object] | None = None,
        device: str = SUITE,
        token: str | None = None,
    ) -> str:
        """The body of the answer, failing on anything but success - with the body of
        that too, which is where Jellyfin says what it objected to."""
        token = self.token if token is None else token
        command = (
            f"curl -s --fail-with-body -X {method} "
            f"-H {shlex.quote('Authorization: ' + self.authorization(device, token))} "
            f"-H 'Content-Type: application/json' "
        )
        if body is not None:
            command += f"-d {shlex.quote(json.dumps(body))} "
        return self.machine.succeed(command + shlex.quote(self.base + path))

    def get(self, path: str) -> object:
        """The answer, parsed. What shape it is in is the caller's to say."""
        return cast(object, json.loads(self.request("GET", path)))

    def sign_in(self, device: str) -> SignedIn:
        answer = self.request(
            "POST",
            "/Users/AuthenticateByName",
            {"Username": USER, "Pw": PASSWORD},
            device=device,
            token="",
        )
        return cast(SignedIn, json.loads(answer))

    def post(self, path: str, body: dict[str, object] | None = None) -> str:
        return self.request("POST", path, {} if body is None else body)

    def items(self, kind: str) -> list[Item]:
        """Every item of one kind, however deep in the libraries it sits."""
        path = f"/Items?userId={self.user}&Recursive=true&IncludeItemTypes={kind}"
        return cast(Items, self.get(path))["Items"]

    def session(self) -> Session | None:
        """plexmpv's session, as a controller would find it: by the device it runs on."""
        sessions = cast(list[Session], self.get(f"/Sessions?deviceId={PLAYER}"))
        return sessions[0] if sessions else None

    # --- bringing it up ---------------------------------------------------------

    @override
    def boot(self) -> None:
        self.machine.wait_for_unit("jellyfin.service")
        self.machine.wait_for_open_port(8096, timeout=180)
        # The port opens well before the server is ready, and in two stages. While it
        # migrates its database a stand-in answers there, which answers
        # `/System/Info/Public` and nothing else. Then the real server takes over and is
        # a 503 to everything but ping until it has finished starting. So ping says the
        # real server is the one answering, and only after that does anything else
        # answering mean it is ready.
        self.machine.wait_until_succeeds(
            f"curl -sf {self.base}/System/Ping", timeout=300
        )
        self.machine.wait_until_succeeds(
            f"curl -sf {self.base}/System/Info/Public", timeout=300
        )

    @override
    def config(self) -> dict[str, object]:
        # A sign-in of plexmpv's own, under the device id it will present, exactly as
        # `plexmpv login` would leave it.
        answer = self.sign_in(PLAYER)
        public = cast(PublicInfo, self.get("/System/Info/Public"))
        return {
            "client_id": PLAYER,
            "server": {"kind": "jellyfin", "id": public["Id"]},
            "jellyfin": [
                {
                    "id": public["Id"],
                    "name": public["ServerName"],
                    "base": self.base,
                    "user_id": answer["User"]["Id"],
                    "token": answer["AccessToken"],
                }
            ],
        }

    @override
    def prepare(self) -> None:
        """Finish the wizard, sign in, make a library of each kind and wait for the scan.

        The wizard is open to anyone until it is completed, which is what lets the first
        user be made without one.
        """
        self.post(
            "/Startup/Configuration",
            {
                "UICulture": "en-US",
                "MetadataCountryCode": "US",
                "PreferredMetadataLanguage": "en",
            },
        )
        # Asked before it is set: the first user is made on first asking.
        self.get("/Startup/User")
        self.post("/Startup/User", {"Name": USER, "Password": PASSWORD})
        self.post("/Startup/Complete")

        answer = self.sign_in(SUITE)
        self.token = answer["AccessToken"]
        self.user = answer["User"]["Id"]

        for name, kind, location in [
            ("Films", "movies", PATHS["movies"]),
            ("Shows", "tvshows", PATHS["shows"]),
            ("Music", "music", PATHS["music"]),
        ]:
            self.post(
                f"/Library/VirtualFolders?name={name}&collectionType={kind}"
                + f"&paths={location.replace('/', '%2F')}&refreshLibrary=false",
                {"LibraryOptions": {}},
            )
        # One scan once every library exists, rather than one asked for with each. Since
        # 12.1 a library's own request is dropped while any scan is running, on the
        # grounds that the running one will pick the new library up. Here it did not: the
        # shows, added while the films were being scanned, were never scanned at all. A
        # refresh cancels whatever is running and starts again, so it sees all three.
        self.post("/Library/Refresh")

        # The scan is what actually takes the time, and a library that exists with
        # nothing in it yet would fail every assertion below for the wrong reason.
        for kind, expected in [
            ("Movie", 1),
            ("Episode", FIXTURE["show"]["total"]),
            ("Audio", FIXTURE["album"]["total"]),
        ]:
            found = 0
            for _ in range(60):
                found = len(self.items(kind))
                if found >= expected:
                    break
                self.machine.sleep(5)
            else:
                raise Exception(f"{kind} only ever held {found} of {expected} items")

    # --- finding things ---------------------------------------------------------

    # Each lookup names what it did find when it fails, since the test log shows what
    # was asked and never what came back - and a name read some other way than expected
    # is the likeliest reason for a miss.

    @override
    def film(self, title: str) -> str:
        films = self.items("Movie")
        for item in films:
            if named(item["Name"], title):
                return item["Id"]
        raise Exception(
            f"no film called {title} among {[item['Name'] for item in films]}"
        )

    @override
    def episode(self, show: str, season: int, number: int) -> str:
        episodes = self.items("Episode")
        for item in episodes:
            if (
                named(item.get("SeriesName"), show)
                and item.get("ParentIndexNumber") == season
                and item.get("IndexNumber") == number
            ):
                return item["Id"]
        found = [
            (
                item.get("SeriesName"),
                item.get("ParentIndexNumber"),
                item.get("IndexNumber"),
            )
            for item in episodes
        ]
        raise Exception(f"no {show} s{season}e{number} among {found}")

    @override
    def track(self, artist: str, album: str, number: int) -> str:
        tracks = self.items("Audio")
        for item in tracks:
            if (
                item.get("AlbumArtist") == artist
                and item.get("Album") == album
                and item.get("IndexNumber") == number
            ):
                return item["Id"]
        found = [
            (item.get("AlbumArtist"), item.get("Album"), item.get("IndexNumber"))
            for item in tracks
        ]
        raise Exception(f"no {artist} / {album} track {number} among {found}")

    @override
    def episode_queue(self) -> tuple[int, int]:
        # A controller sending one episode is answered with it and everything after it
        # in the show: the server rewrites the list on the way through, for a viewer
        # who lets episodes play on - which a new user does.
        show = FIXTURE["show"]
        return show["after"] + 1, 0

    # --- being a controller -----------------------------------------------------

    # How the suite's three words are said here.
    VERBS: ClassVar[dict[str, str]] = {
        "pause": "Pause",
        "resume": "Unpause",
        "stop": "Stop",
    }

    @override
    def await_castable(self) -> None:
        """Wait until the server offers plexmpv to controllers.

        A session appears as soon as plexmpv asks anything, but nothing can be cast to it
        until it has said what it plays and what it can be told - which it only does once
        its socket is open, since that is where commands would arrive.
        """
        for _ in range(30):
            session = self.session()
            if (
                session
                and "Video" in session.get("PlayableMediaTypes", [])
                and session.get("SupportedCommands")
            ):
                return
            self.machine.sleep(2)
        raise Exception(f"plexmpv was never offered to controllers: {self.session()}")

    @override
    def send_play(self, item: str) -> None:
        # One id, the way a controller asks for a single thing, which leaves what follows
        # it to the player - the question the queue subtests are asking.
        session = self.session()
        assert session, "plexmpv has no session to be told to play"
        self.post(
            f"/Sessions/{session['Id']}/Playing?playCommand=PlayNow&itemIds={item}"
        )

    @override
    def send(self, verb: str) -> None:
        session = self.session()
        assert session, "plexmpv has no session to be told anything"
        self.post(f"/Sessions/{session['Id']}/Playing/{self.VERBS[verb]}")

    # --- reading back what it thinks happened -----------------------------------

    @override
    def await_progress(self, item: str, timeout: int = 150) -> int | None:
        """The position the server remembers for an item, once it remembers one.

        Jellyfin forgets a position in the first few percent of anything, so this is
        waited for rather than read once.
        """
        for _ in range(timeout // 5):
            path = f"/UserItems/{item}/UserData?userId={self.user}"
            ticks = cast(UserData, self.get(path)).get("PlaybackPositionTicks")
            if ticks:
                return ticks // TICKS
            self.machine.sleep(5)
        return None

    @override
    def await_queue(self, kind: str, item: str, timeout: int = 60) -> list[str]:
        """The queue plexmpv told the server about, once it is the one `item` is in.

        Jellyfin keeps no queue of its own, so this is plexmpv's, repeated back off its
        session. It only takes one from the report that ends a play - every progress
        report carries it too, and the server leaves it unread - so the play is ended
        first, which is why the suite asks this last. The session keeps a queue until
        told another, so the wait is for one holding this item, not merely for one.
        """
        self.stop()
        queue: list[str] = []
        for _ in range(timeout // 2):
            session = self.session()
            queued = session.get("NowPlayingQueue") if session else None
            queue = [entry["Id"] for entry in queued or []]
            if item in queue:
                return queue
            self.machine.sleep(2)
        raise Exception(
            f"the server never held a queue with {item} in it; last: {queue}"
        )
