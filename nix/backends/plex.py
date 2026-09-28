# Plex Media Server, as the suite needs to be able to question it.
#
# An unclaimed server answers local requests without an account, which is what makes this
# usable in a sandbox with no route to plex.tv. It shows only its side effects - there is
# no way to ask it what it was sent - but it rejects anything malformed, and that is the
# half a stub cannot do.

import json

# Plex's own numbering for what a library row is. Passed as `type=` to filter a section
# down to one kind, which is also the cheapest way to watch a scan finish.
MOVIE = 1
SHOW = 2
EPISODE = 4
TRACK = 10


class Server(Backend):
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

    def __init__(self, machine):
        super().__init__(machine)
        self.sections = {}

    # --- asking -----------------------------------------------------------------

    def raw(self, path):
        return self.machine.succeed(f"curl -s {self.headers} '{self.base}{path}'")

    def get(self, path, patience=12):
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
                return json.loads(body)["MediaContainer"]
            except (json.JSONDecodeError, KeyError, TypeError):
                if attempt + 1 == patience:
                    raise Exception(f"GET {path} never answered with a container: {body[:300]}")
                self.machine.sleep(5)
        raise Exception(f"GET {path} was never asked")

    def items(self, section, kind):
        return self.get(f"/library/sections/{section}/all?type={kind}").get("Metadata", [])

    # --- bringing it up ---------------------------------------------------------

    def boot(self):
        self.machine.wait_for_unit("plex.service")
        self.machine.wait_for_open_port(32400, timeout=180)

    def config(self):
        return {
            "client_id": "11111111-2222-3333-4444-555555555555",
            "token": "unclaimed",
            "server_id": "local",
            "server_uri": self.base,
            "server_token": "unclaimed",
        }

    def prepare(self):
        """Make a library of each kind and wait for the scanner to find everything.

        A fresh server refuses writes while it comes up, and in more than one way: 503
        "running database migrations", then 400 "still starting up". Retried until the
        section exists rather than matched on the excuse.
        """
        wanted = [
            ("Films", "movie", "tv.plex.agents.movie", "Plex Movie", PATHS["movies"]),
            ("Shows", "show", "tv.plex.agents.series", "Plex TV Series", PATHS["shows"]),
            ("Music", "artist", "tv.plex.agents.music", "Plex Music", PATHS["music"]),
        ]

        for name, kind, agent, scanner, location in wanted:
            create = (
                f"curl -s {self.headers} -X POST '{self.base}/library/sections"
                f"?name={name}&type={kind}&agent={agent}"
                f"&scanner={scanner.replace(' ', '%20')}&language=en-US"
                f"&location={location.replace('/', '%2F')}'"
            )
            for _ in range(60):
                answer = self.machine.succeed(create)
                # Read back as text rather than as a container: this runs while the server
                # is at its least willing to answer in any particular shape, and all that
                # is being asked is whether the name is there yet.
                if name in self.raw("/library/sections"):
                    break
                self.machine.sleep(5)
            else:
                raise Exception(f"plex never accepted a {name} library; last answer: {answer[:300]}")

        self.sections = {
            section["title"]: section["key"]
            for section in self.get("/library/sections")["Directory"]
        }

        # The scan is what actually takes the time, and a section that exists with nothing
        # in it yet would fail every assertion below for the wrong reason.
        for name, kind, expected in [
            ("Films", MOVIE, 1),
            ("Shows", EPISODE, FIXTURE["show"]["total"]),
            ("Music", TRACK, FIXTURE["album"]["total"]),
        ]:
            section = self.sections[name]
            for _ in range(60):
                found = len(self.items(section, kind))
                if found >= expected:
                    break
                self.machine.sleep(5)
            else:
                raise Exception(f"{name} only ever held {found} of {expected} items")

    # --- finding things ---------------------------------------------------------

    def play_key(self, item):
        return f"/library/metadata/{item}"

    def film(self, title):
        for item in self.items(self.sections["Films"], MOVIE):
            if item["title"] == title:
                return item["ratingKey"]
        raise Exception(f"no film called {title}")

    def episode(self, show, season, number):
        for item in self.items(self.sections["Shows"], EPISODE):
            if (
                item.get("grandparentTitle") == show
                and item.get("parentIndex") == season
                and item.get("index") == number
            ):
                return item["ratingKey"]
        raise Exception(f"no {show} s{season}e{number}")

    def track(self, artist, album, number):
        for item in self.items(self.sections["Music"], TRACK):
            if (
                item.get("grandparentTitle") == artist
                and item.get("parentTitle") == album
                and item.get("index") == number
            ):
                return item["ratingKey"]
        raise Exception(f"no {artist} / {album} track {number}")

    # --- reading back what it thinks happened -----------------------------------

    def await_progress(self, machine, item, timeout=150):
        """The position the server remembers for an item, once it remembers one."""
        for _ in range(timeout // 5):
            metadata = self.get(f"/library/metadata/{item}")["Metadata"][0]
            if metadata.get("viewOffset"):
                return metadata["viewOffset"]
            machine.sleep(5)
        return None

    def await_queue(self, machine, kind: str) -> list:
        """The server's own copy of the play queue, item ids in the order it holds them.

        Plex builds the queue itself and names it on the timeline, so the player's
        timeline says which queue to go and read.
        """
        line = await_timeline(machine, "playQueueID", kind)
        queue = self.get(f"/playQueues/{line['playQueueID']}")
        return [item["ratingKey"] for item in queue.get("Metadata", [])]
