# The driver type-checks the joined script before running it, so every method has to
# exist here even where only a real server is ever asked it; the ones a stub cannot
# answer raise rather than being left out.

from collections.abc import Iterator
from typing import ClassVar, override
from xml.etree import ElementTree

OFF = "off"


class Backend:
    real: bool = False

    adds: bool = False

    # Whether this server can convert a file here. Plex fetches even its decoders
    # from plex.tv on first use, and a test VM has no network.
    converts: bool = False

    base: str = ""

    def __init__(self, machine: BaseMachine) -> None:
        self.machine: BaseMachine = machine

    def unanswerable(self, question: str) -> NotImplementedError:
        return NotImplementedError(
            f"{type(self).__name__} at {self.base} cannot {question}"
        )

    def boot(self) -> None:
        raise self.unanswerable("be booted")

    def config(self) -> dict[str, object]:
        raise self.unanswerable("be signed in to")

    def prepare(self) -> None:
        raise self.unanswerable("make a library")

    def film(self, title: str) -> str:
        raise self.unanswerable(f"find the film {title}")

    def episode(self, show: str, season: int, number: int) -> str:
        raise self.unanswerable(f"find {show} s{season}e{number}")

    def track(self, artist: str, album: str, number: int) -> str:
        raise self.unanswerable(f"find {artist} / {album} track {number}")

    def stream(self, item: str, kind: str, title: str) -> str:
        raise self.unanswerable(f"find the {kind} stream {title} of {item}")

    def episode_queue(self) -> tuple[int, int]:
        raise self.unanswerable("say what an episode queues")

    def await_castable(self) -> None:
        raise self.unanswerable("be a controller")

    def await_uncastable(self) -> None:
        raise self.unanswerable("be a controller")

    def send_play(self, item: str, offset_ms: int = 0) -> None:
        raise self.unanswerable(f"ask for {item} to be played from {offset_ms}ms")

    def send(self, verb: str) -> None:
        raise self.unanswerable(f"say {verb}")

    def seek(self, ms: int) -> None:
        raise self.unanswerable(f"seek to {ms}ms")

    def send_streams(
        self, audio: str | None = None, subtitle: str | None = None
    ) -> None:
        raise self.unanswerable(f"pick audio {audio} and subtitle {subtitle}")

    def add(self, item: str, next: bool) -> None:
        raise self.unanswerable(f"add {item} {'next' if next else 'last'}")

    def play(self, item: str, offset_ms: int = 0) -> None:
        self.send_play(item, offset_ms)
        await_mpv(self.machine)

    def pause(self) -> None:
        self.send("pause")

    def resume(self) -> None:
        self.send("resume")

    def stop(self) -> None:
        self.send("stop")
        await_no_mpv(self.machine)

    def next(self) -> None:
        self.send("next")

    def previous(self) -> None:
        self.send("previous")

    def position(self, item: str) -> int | None:
        raise self.unanswerable(f"say how far into {item} it got")

    def played(self, item: str) -> bool:
        raise self.unanswerable(f"say whether {item} was watched")

    def chosen(self, item: str, kind: str) -> str | None:
        raise self.unanswerable(f"say which {kind} stream of {item} is picked")

    def now_playing(self) -> str | None:
        raise self.unanswerable("say what is playing")

    def prefer_subtitles(self, items: list[str]) -> None:
        raise self.unanswerable(f"be told to show subtitles with {items}")

    def await_progress(self, item: str, timeout: int = 150) -> int | None:
        """A server remembers nothing of a position in the first few percent of
        anything, so this is waited for rather than read once.
        """
        for _ in range(timeout // 5):
            ms = self.position(item)
            if ms:
                return ms
            self.machine.sleep(5)
        return None

    def await_position(self, item: str, ms: int, slack_ms: int = 10_000) -> int | None:
        last: int | None = None
        for _ in range(30):
            last = self.position(item)
            if last is not None and abs(last - ms) <= slack_ms:
                return last
            self.machine.sleep(2)
        return last

    def await_played(self, item: str, timeout: int = 60) -> bool:
        for _ in range(timeout // 2):
            if self.played(item):
                return True
            self.machine.sleep(2)
        return False

    def await_now_playing(self, item: str, timeout: int = 60) -> None:
        playing: str | None = None
        for _ in range(timeout // 2):
            playing = self.now_playing()
            if playing == item:
                return
            self.machine.sleep(2)
        raise Exception(f"the server never showed {item} playing: it shows {playing}")

    def await_chosen(
        self, item: str, kind: str, stream: str, timeout: int = 60
    ) -> None:
        chosen: str | None = None
        for _ in range(timeout // 2):
            chosen = self.chosen(item, kind)
            if chosen == stream:
                return
            self.machine.sleep(2)
        raise Exception(
            f"the server never took {kind} {stream} as picked: it has {chosen}"
        )

    def await_queue(self, kind: str, item: str) -> list[str]:
        raise self.unanswerable(f"say what {kind} queue {item} is in")

    def reports(self) -> list[dict[str, str]] | None:
        return None


class PlexCast(Backend):
    CAST: str = "http://localhost:32500"

    # The protocol wants a command id that only ever goes up; a player may ignore a
    # repeat.
    _commands: ClassVar[Iterator[int]] = iter(range(1, 10_000))

    VERBS: ClassVar[dict[str, str]] = {
        "pause": "playback/pause",
        "resume": "playback/play",
        "stop": "playback/stop",
        "next": "playback/skipNext",
        "previous": "playback/skipPrevious",
    }

    def command(self, path: str, **params: str | int) -> str:
        params["commandID"] = next(self._commands)
        query = "&".join(f"{k}={v}" for k, v in params.items())
        return self.machine.succeed(f"curl -sf '{self.CAST}/player/{path}?{query}'")

    @override
    def await_castable(self) -> None:
        self.machine.wait_for_open_port(32500)
        resources = self.machine.succeed(f"curl -sf {self.CAST}/resources")
        assert 'product="shelfmpv"' in resources, resources

    @override
    def await_uncastable(self) -> None:
        self.machine.wait_for_closed_port(32500)

    @override
    def send_play(self, item: str, offset_ms: int = 0) -> None:
        self.command(
            "playback/playMedia", key=f"/library/metadata/{item}", offset=offset_ms
        )

    @override
    def send(self, verb: str) -> None:
        self.command(self.VERBS[verb])

    @override
    def seek(self, ms: int) -> None:
        self.command("playback/seekTo", offset=ms)

    @override
    def send_streams(
        self, audio: str | None = None, subtitle: str | None = None
    ) -> None:
        picked: dict[str, str | int] = {}
        if audio is not None:
            picked["audioStreamID"] = audio
        if subtitle is not None:
            picked["subtitleStreamID"] = "0" if subtitle == OFF else subtitle
        self.command("playback/setStreams", **picked)

    @override
    def now_playing(self) -> str | None:
        line = self.timeline()
        return line.get("ratingKey") if line.get("state") != "stopped" else None

    def timeline(self, kind: str = "video") -> dict[str, str]:
        document = self.command("timeline/poll")
        for line in ElementTree.fromstring(document):
            if line.get("type") == kind:
                return line.attrib
        raise Exception(f"no {kind} timeline in {document}")

    def await_timeline(
        self, key: str, kind: str = "video", timeout: int = 60
    ) -> dict[str, str]:
        """Some of what a timeline reports is settled after playback starts - the
        queue is built once mpv is already running - so wait rather than read once.
        """
        for _ in range(timeout // 2):
            line = self.timeline(kind)
            if line.get(key):
                return line
            self.machine.sleep(2)
        raise Exception(
            f"{key} never appeared on the {kind} timeline: {self.timeline(kind)}"
        )
