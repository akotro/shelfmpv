# What the suite is allowed to ask of a server, written down once.
#
# Every backend subclasses this, which is the whole of the contract between the shared
# assertions and the server behind them. Adding a backend means answering these questions
# and nothing else; adding an assertion means either using what is here or adding to it
# here, where both backends have to reckon with it rather than one quietly drifting.
#
# That includes being a controller. How a remote reaches the player is where the servers
# differ most: a Plex controller talks to plexmpv directly, while a Jellyfin one asks the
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


class Backend:
    """A server the suite can drive and then question."""

    # Whether this server can actually contradict a wrong request. A stub answers `200`
    # to anything, so an assertion against one says only that we sent what we decided to
    # send - the suite reads this and skips the subtests that would mean nothing.
    real: bool = False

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
        """The `config.json` that points plexmpv at this server.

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
        """Wait until a controller could find plexmpv and tell it what to do."""
        raise self.unanswerable("be a controller")

    def send_play(self, item: str) -> None:
        """Ask for an item to be played, the way this server's controllers do."""
        raise self.unanswerable(f"ask for {item} to be played")

    def send(self, verb: str) -> None:
        """One of `pause`, `resume` or `stop`, the way this server's controllers say it."""
        raise self.unanswerable(f"say {verb}")

    def play(self, item: str) -> None:
        self.send_play(item)
        await_mpv(self.machine)

    def pause(self) -> None:
        self.send("pause")

    def resume(self) -> None:
        self.send("resume")

    def stop(self) -> None:
        self.send("stop")
        await_no_mpv(self.machine)

    # --- reading back what it thinks happened -----------------------------------

    def await_progress(self, item: str) -> int | None:
        """The position the server remembers for an item, or nothing if it never did."""
        raise self.unanswerable(f"say how far into {item} it got")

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
    """A server whose controllers talk to plexmpv directly, over Plex's cast protocol."""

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
        assert 'product="plexmpv"' in resources, resources

    @override
    def send_play(self, item: str) -> None:
        self.command("playback/playMedia", key=f"/library/metadata/{item}", offset=0)

    @override
    def send(self, verb: str) -> None:
        self.command(self.VERBS[verb])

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
