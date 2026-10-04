# What a vm test script finds already in scope, for basedpyright's benefit.
#
# None of the python under `nix/` is run as it is written. `suite.nix` joins the files
# into one script - driver, then backend, then one server, then the suite - and the NixOS
# test driver runs that with its own names already defined. Each file uses what an
# earlier one or the driver defined, which a checker reading one file at a time can
# only take to be undefined. This says where each comes from. The driver itself checks
# the joined script with `ty`, which needs none of this.
#
# Everything here is either re-exported from where it is really defined or describes
# something with no python definition at all, so there is nothing to keep in step.

from contextlib import AbstractContextManager
from typing import TypedDict

# `cast` is imported by `driver.py`, and so is already there for every file after it.
# Importing it again is what the driver's own lint objects to: `driver.py` only uses it
# inside a function, so by the time a later file imports it the first looks unused.
from typing import cast as cast

from lib.backend import OFF as OFF
from lib.backend import Backend as Backend
from lib.backend import PlexCast as PlexCast
from lib.driver import Entry as Entry
from lib.driver import await_mpv as await_mpv
from lib.driver import await_mpv_chosen as await_mpv_chosen
from lib.driver import await_mpv_file as await_mpv_file
from lib.driver import await_mpv_playlist as await_mpv_playlist
from lib.driver import await_mpv_position as await_mpv_position
from lib.driver import await_mpv_state as await_mpv_state
from lib.driver import await_no_mpv as await_no_mpv
from lib.driver import mpv_chosen as mpv_chosen
from lib.driver import mpv_cmdline as mpv_cmdline
from lib.driver import mpv_get as mpv_get
from lib.driver import mpv_playlist as mpv_playlist
from lib.driver import mpv_position as mpv_position
from lib.driver import mpv_set as mpv_set
from lib.driver import mpv_tracks as mpv_tracks
from lib.driver import start_player as start_player
from lib.driver import write_config as write_config
from test_driver.machine import BaseMachine as BaseMachine
from test_driver.machine import QemuMachine as QemuMachine

# --- from the test driver -------------------------------------------------------

def subtest(str: str) -> AbstractContextManager[None]: ...

# The one machine `suite.nix` declares.
player: QemuMachine

# --- from suite.nix -------------------------------------------------------------

# What `media.nix` says the library holds. Handed over as JSON, so this is its shape
# written down rather than a type anything in nix could check.

class Movie(TypedDict):
    title: str
    year: int

class Playing(TypedDict):
    season: int
    episode: int

class Tracks(TypedDict):
    title: str
    audio: list[str]
    subtitles: list[str]

class Walked(TypedDict):
    season: int
    episode: int
    subtitled: bool

class Show(TypedDict):
    title: str
    playing: Playing
    before: int
    after: int
    total: int
    walk: list[Walked]

class Album(TypedDict):
    artist: str
    title: str
    playing: int
    before: int
    after: int
    total: int

class Fixture(TypedDict):
    films: int
    movie: Movie
    tracks: Tracks
    show: Show
    album: Album

class Paths(TypedDict):
    movies: str
    shows: str
    music: str

FIXTURE: Fixture
PATHS: Paths

# The backend in use, made by `suite.nix` just before the suite runs.
server: Backend

# Where the stub keeps what it was sent. Prepended to `fake.py` alone.
RECORD: str
