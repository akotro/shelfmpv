# What the suite is allowed to ask of a server, written down once.
#
# Every backend subclasses this, which is the whole of the contract between the shared
# assertions and the server behind them. Adding a backend means answering these questions
# and nothing else; adding an assertion means either using what is here or adding to it
# here, where both backends have to reckon with it rather than one quietly drifting.
#
# That includes being a controller. How a remote reaches the player is where the servers
# differ most: a Plex controller talks to shelfmpv directly, while a Jellyfin one asks the
# server and the server passes it on. So telling the player what to do is the backend's
# to say as well, and the suite only ever says "play this" and "pause".
#
# The test driver type-checks the script before running it, so the methods have to exist
# on the class even where a particular server will never be asked them. That is why the
# ones only a real server can answer raise rather than being left out: a stub that is
# asked anyway fails loudly instead of being silently skipped.

from collections.abc import Iterator
from typing import ClassVar, override
from xml.etree import ElementTree

# What `send_streams` is given to mean no subtitle, which each server says its own way.
OFF = "off"


class Backend:
    """A server the suite can drive and then question."""

    # Whether this server can actually contradict a wrong request. A stub answers `200`
    # to anything, so an assertion against one says only that we sent what we decided to
    # send - the suite reads this and skips the subtests that would mean nothing.
    real: bool = False

    # Whether a controller of this server can add to what is playing. Plex's can, by
    # telling the player its queue changed, but shelfmpv does not listen for that yet.
    adds: bool = False

    # Whether this server can make a conversion of a file here. Plex fetches even its
    # decoders from plex.tv the first time one is wanted, and a test VM has no network,
    # so a Plex conversion here fails to start for a reason that is nothing to do with us.
    converts: bool = False

    base: str = ""

    def __init__(self, machine: BaseMachine) -> None:
        self.machine: BaseMachine = machine

    def unanswerable(self, question: str) -> NotImplementedError:
        """What a server that cannot answer something raises, saying what it was asked."""
        return NotImplementedError(
            f"{type(self).__name__} at {self.base} cannot {question}"
        )

    # --- bringing it up ---------------------------------------------------------

    def boot(self) -> None:
        """Wait until the server answers."""
        raise self.unanswerable("be booted")

    def config(self) -> dict[str, object]:
        """The `config.json` that points shelfmpv at this server.

        Signing in is an interactive flow no test VM can finish on its own, and the file
        is the only part of it that matters here.
        """
        raise self.unanswerable("be signed in to")

    def prepare(self) -> None:
        """Make a library out of the media on disk and wait for it to be indexed."""
        raise self.unanswerable("make a library")

    # --- naming things ----------------------------------------------------------

    def film(self, title: str) -> str:
        raise self.unanswerable(f"find the film {title}")

    def episode(self, show: str, season: int, number: int) -> str:
        raise self.unanswerable(f"find {show} s{season}e{number}")

    def track(self, artist: str, album: str, number: int) -> str:
        raise self.unanswerable(f"find {artist} / {album} track {number}")

    def stream(self, item: str, kind: str, title: str) -> str:
        """The id a controller names one of an item's streams by, found by its title.

        `kind` is `audio` or `subtitle`.
        """
        raise self.unanswerable(f"find the {kind} stream {title} of {item}")

    def episode_queue(self) -> tuple[int, int]:
        """What a controller asking for the fixture's episode is meant to get queued: how
        many episodes, and how many of them before the one asked for.

        The server's to say rather than the suite's, because the servers disagree. Asked
        for one episode, a Plex controller is answered with the show; a Jellyfin one is
        answered with the rest of it, since that is the list its server sends.
        """
        raise self.unanswerable("say what an episode queues")

    # --- being a controller -----------------------------------------------------

    def await_castable(self) -> None:
        """Wait until a controller could find shelfmpv and tell it what to do."""
        raise self.unanswerable("be a controller")

    def await_uncastable(self) -> None:
        """Wait until a controller could no longer reach shelfmpv - so that, started
        again, the one it can reach is the new one."""
        raise self.unanswerable("be a controller")

    def send_play(self, item: str, offset_ms: int = 0) -> None:
        """Ask for an item to be played, the way this server's controllers do."""
        raise self.unanswerable(f"ask for {item} to be played from {offset_ms}ms")

    def send(self, verb: str) -> None:
        """One of `pause`, `resume`, `stop`, `next` or `previous`, the way this server's
        controllers say it."""
        raise self.unanswerable(f"say {verb}")

    def seek(self, ms: int) -> None:
        raise self.unanswerable(f"seek to {ms}ms")

    def send_streams(
        self, audio: str | None = None, subtitle: str | None = None
    ) -> None:
        """Pick tracks by the ids `stream` finds, or `OFF` for no subtitle."""
        raise self.unanswerable(f"pick audio {audio} and subtitle {subtitle}")

    def add(self, item: str, next: bool) -> None:
        """Add to what is playing: straight after the playing item, or at the end."""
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

    # --- reading back what it thinks happened -----------------------------------

    def position(self, item: str) -> int | None:
        """The milliseconds into an item the server would resume it from, if any."""
        raise self.unanswerable(f"say how far into {item} it got")

    def played(self, item: str) -> bool:
        """Whether the server counts an item as watched."""
        raise self.unanswerable(f"say whether {item} was watched")

    def chosen(self, item: str, kind: str) -> str | None:
        """The id of the stream of one kind the server believes is picked for an item."""
        raise self.unanswerable(f"say which {kind} stream of {item} is picked")

    def now_playing(self) -> str | None:
        """The item the server believes shelfmpv is playing, as a controller sees it."""
        raise self.unanswerable("say what is playing")

    def prefer_subtitles(self, items: list[str]) -> None:
        """Have the server pick the subtitle file beside each of these items to be shown
        with it, which no server does for a new user on its own."""
        raise self.unanswerable(f"be told to show subtitles with {items}")

    def await_progress(self, item: str, timeout: int = 150) -> int | None:
        """The position the server remembers for an item, once it remembers one.

        A server forgets a position in the first few percent of anything, so this is
        waited for rather than read once.
        """
        for _ in range(timeout // 5):
            ms = self.position(item)
            if ms:
                return ms
            self.machine.sleep(5)
        return None

    def await_position(self, item: str, ms: int, slack_ms: int = 10_000) -> int | None:
        """The position the server remembers for an item, once it is near `ms` - or the
        last one it had, if it never is."""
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
        """The server's copy of the play queue `item` is playing in, ids in its order.

        Asked last of anything about a play, because asking may end it: a server that
        only learns a queue from the report that ends a play has to be shown one.

        `kind` is which of the player's timelines to look at, because a player publishes
        one per media type and a track says nothing on the video one.

        Plex builds the queue and names it on the timeline; a backend with no server-side
        queue is told one by the client and can read it back off the session. Both are
        answering the same question - what does the server believe is queued - which is
        why it is one method and not two.
        """
        raise self.unanswerable(f"say what {kind} queue {item} is in")

    def reports(self) -> list[dict[str, str]] | None:
        """Every progress report the server was sent, where it kept them.

        The one thing a stub does better than the real thing: it can be asked what it
        received rather than only shown what it did with it. Nothing real answers this.
        """
        return None


class PlexCast(Backend):
    """A server whose controllers talk to shelfmpv directly, over Plex's cast protocol."""

    CAST: str = "http://localhost:32500"

    # Plex's protocol wants a command id that only ever goes up, and a player is entitled
    # to ignore one that repeats. Kept here so no caller has to remember it.
    _commands: ClassVar[Iterator[int]] = iter(range(1, 10_000))

    # How the suite's three words are said here. Resuming is `play`, which is also why
    # it cannot simply be the word the suite uses.
    VERBS: ClassVar[dict[str, str]] = {
        "pause": "playback/pause",
        "resume": "playback/play",
        "stop": "playback/stop",
        "next": "playback/skipNext",
        "previous": "playback/skipPrevious",
    }

    def command(self, path: str, **params: str | int) -> str:
        """One controller command, with the rising command id the protocol asks for."""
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
            # There is no stream 0, which is how Plex says none.
            picked["subtitleStreamID"] = "0" if subtitle == OFF else subtitle
        self.command("playback/setStreams", **picked)

    @override
    def now_playing(self) -> str | None:
        line = self.timeline()
        return line.get("ratingKey") if line.get("state") != "stopped" else None

    def timeline(self, kind: str = "video") -> dict[str, str]:
        """The attributes of one `Timeline` element, as a dict of strings.

        A player publishes one element per media type and controllers read whichever they
        care about, so this picks the one asked for rather than the first.
        """
        document = self.command("timeline/poll")
        for line in ElementTree.fromstring(document):
            if line.get("type") == kind:
                return line.attrib
        raise Exception(f"no {kind} timeline in {document}")

    def await_timeline(
        self, key: str, kind: str = "video", timeout: int = 60
    ) -> dict[str, str]:
        """The timeline once it carries a value for `key`.

        Several of the things a timeline reports are settled after playback starts rather
        than with it - the play queue is built once mpv is already running - so a poll
        that happens to be early is expected rather than a failure.
        """
        for _ in range(timeout // 2):
            line = self.timeline(kind)
            if line.get(key):
                return line
            self.machine.sleep(2)
        raise Exception(
            f"{key} never appeared on the {kind} timeline: {self.timeline(kind)}"
        )
