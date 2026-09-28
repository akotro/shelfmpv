# What the suite is allowed to ask of a server, written down once.
#
# Every backend subclasses this, which is the whole of the contract between the shared
# assertions and the server behind them. Adding a backend means answering these questions
# and nothing else; adding an assertion means either using what is here or adding to it
# here, where both backends have to reckon with it rather than one quietly drifting.
#
# The test driver type-checks the script before running it, so the methods have to exist
# on the class even where a particular server will never be asked them. That is why the
# ones only a real server can answer raise rather than being left out: a stub that is
# asked anyway fails loudly instead of being silently skipped.


class Backend:
    """A server the suite can drive and then question."""

    # Whether this server can actually contradict a wrong request. A stub answers `200`
    # to anything, so an assertion against one says only that we sent what we decided to
    # send - the suite reads this and skips the subtests that would mean nothing.
    real = False

    base = ""

    def __init__(self, machine):
        self.machine = machine

    # --- bringing it up ---------------------------------------------------------

    def boot(self):
        """Wait until the server answers."""
        raise NotImplementedError

    def config(self) -> dict:
        """The `config.json` that points plexmpv at this server.

        Signing in is an interactive flow against an account service no test VM can
        reach, and the file is the only part of it that matters here.
        """
        raise NotImplementedError

    def prepare(self):
        """Make a library out of the media on disk and wait for it to be indexed."""
        raise NotImplementedError

    # --- naming things ----------------------------------------------------------

    def play_key(self, item: str) -> str:
        """What a controller puts in `playMedia?key=` to start this item."""
        return f"/library/metadata/{item}"

    def film(self, title: str) -> str:
        raise NotImplementedError

    def episode(self, show: str, season: int, number: int) -> str:
        raise NotImplementedError

    def track(self, artist: str, album: str, number: int) -> str:
        raise NotImplementedError

    # --- reading back what it thinks happened -----------------------------------

    def await_progress(self, machine, item: str):
        """The position the server remembers for an item, or nothing if it never did."""
        raise NotImplementedError

    def await_queue(self, machine, kind: str) -> list:
        """The server's copy of the play queue, item ids in the order it holds them.

        `kind` is which of the player's timelines to look at, because a player publishes
        one per media type and a track says nothing on the video one.

        Plex builds the queue and names it on the timeline; a backend with no server-side
        queue is told one by the client and can read it back off the session. Both are
        answering the same question - what does the server believe is queued - which is
        why it is one method and not two.
        """
        raise NotImplementedError

    def reports(self) -> list | None:
        """Every progress report the server was sent, where it kept them.

        The one thing a stub does better than the real thing: it can be asked what it
        received rather than only shown what it did with it. Nothing real answers this.
        """
        return None
