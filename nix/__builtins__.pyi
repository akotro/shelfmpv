# None of the python under `nix/` runs as it is written: `suite.nix` joins the files into
# one script, which the NixOS test driver runs with its own names already in scope.

from contextlib import AbstractContextManager
from typing import TypedDict

# Already imported by `driver.py`, so in scope for every file after it; importing it
# again anywhere trips the joined script's lint.
from typing import cast as cast

from lib.backend import OFF as OFF
from lib.backend import Backend as Backend
from lib.backend import PlexCast as PlexCast
from lib.driver import CONFIG as CONFIG
from lib.driver import STATE as STATE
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
from lib.driver import write_json as write_json
from test_driver.machine import BaseMachine as BaseMachine
from test_driver.machine import QemuMachine as QemuMachine

def subtest(str: str) -> AbstractContextManager[None]: ...

player: QemuMachine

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

server: Backend

RECORD: str
