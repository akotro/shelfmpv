# Setting shelfmpv up and looking inside the mpv it starts.
#
# Nothing in here knows which server shelfmpv is pointed at, or how a controller reaches
# it - that differs by server, so it is the backend's to say. What is here is the part
# that does not change: the unit, the config file it reads, and mpv, whose own view of
# what it was handed is the one thing every backend can be checked against the same way.
#
# Read by every suite via `builtins.readFile`, so these are plain functions over a test
# driver `Machine` rather than anything that needs importing.

import json
from collections.abc import Callable
from typing import Required, TypedDict, cast

HOME = "/home/alice/.config/shelfmpv"


class Entry(TypedDict, total=False):
    """One entry of mpv's playlist, as much of it as anything here reads."""

    filename: Required[str]
    # Handed out in the order entries were made, never reused.
    id: Required[int]
    # Only on the entry mpv is on.
    current: bool


# One of mpv's tracks, as much of it as anything here reads. Spelled this way because mpv
# names one of the keys with a hyphen.
Track = TypedDict(
    "Track",
    {
        "type": str,
        "selected": bool,
        "external": bool,
        "title": str,
        "external-filename": str,
    },
    total=False,
)


class Reply(TypedDict, total=False):
    """A line from mpv's ipc socket. Events arrive on it too, and carry no `request_id`."""

    request_id: int
    error: str
    data: object


def write_config(machine: BaseMachine, config: dict[str, object]) -> None:
    """Leave behind the cached connection that signing in would have left.

    `shelfmpv login` is an interactive flow against an account service that a test VM
    cannot reach, and the only part of it that matters here is the file it writes.
    """
    machine.succeed(f"mkdir -p {HOME}")
    machine.succeed(
        f"cat > {HOME}/config.json << 'EOF'\n" + json.dumps(config, indent=2) + "\nEOF"
    )
    machine.succeed("chown -R alice:users /home/alice/.config")


def start_player(machine: BaseMachine, verb: str = "start") -> None:
    machine.wait_for_unit("user@1000.service")
    user = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user {}'"
    machine.succeed(user.format(f"{verb} shelfmpv"))


def await_mpv(machine: BaseMachine) -> None:
    machine.wait_until_succeeds("pgrep -x mpv", timeout=60)


def await_no_mpv(machine: BaseMachine) -> None:
    machine.wait_until_fails("pgrep -x mpv", timeout=60)


def mpv_cmdline(machine: BaseMachine) -> str:
    return machine.succeed("tr '\\0' ' ' < /proc/$(pgrep -x mpv)/cmdline")


def mpv_socket(machine: BaseMachine) -> str:
    """Where mpv is listening, taken from mpv rather than guessed at.

    Read out of the running process and then reached through its own view of the
    filesystem: the path is whatever shelfmpv chose, and a unit given a private `/tmp`
    would put it somewhere the test's own `/tmp` does not reach.
    """
    pid = machine.succeed("pgrep -x mpv").split()[0]
    arguments = machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/cmdline").splitlines()
    for argument in arguments:
        if argument.startswith("--input-ipc-server="):
            return f"/proc/{pid}/root{argument.split('=', 1)[1]}"
    raise Exception(f"mpv was started without an ipc socket: {arguments}")


def mpv_ask(machine: BaseMachine, *command: object) -> Reply:
    """mpv's answer to one command over its socket, told apart from the events around it."""
    ask = json.dumps({"command": list(command), "request_id": 1})
    socket = mpv_socket(machine)
    # mpv opens its socket a moment after starting rather than with it, so a first
    # connection that arrives too early is expected rather than a failure.
    answer = machine.wait_until_succeeds(
        f"echo '{ask}' | socat -T2 - UNIX-CONNECT:{socket}", timeout=30
    )
    for line in answer.splitlines():
        parsed = cast(Reply, json.loads(line))
        if parsed.get("request_id") == 1:
            return parsed
    raise Exception(f"mpv would not answer {command}: {answer}")


def mpv_get(machine: BaseMachine, name: str) -> object:
    """One of mpv's properties, or None while it has none - between files, say."""
    reply = mpv_ask(machine, "get_property", name)
    return reply.get("data") if reply.get("error") == "success" else None


def mpv_set(machine: BaseMachine, name: str, value: object) -> None:
    reply = mpv_ask(machine, "set_property", name, value)
    assert reply.get("error") == "success", f"mpv would not set {name}: {reply}"


def await_mpv_state(
    machine: BaseMachine,
    name: str,
    test: Callable[[object], bool],
    wanted: str,
    timeout: int = 60,
) -> object:
    """One of mpv's properties once it passes `test`, failing with `wanted` and what it
    was instead.

    Everything a controller asks of the player is carried out after the request has been
    answered, so the answer says only that it was heard - what it did is waited for.
    """
    value: object = None
    for _ in range(timeout):
        value = mpv_get(machine, name)
        if test(value):
            return value
        machine.sleep(1)
    raise Exception(f"mpv's {name} never became {wanted}: it is {value}")


def mpv_position(machine: BaseMachine) -> float | None:
    """Seconds into the playing file, or None while there is no playing file."""
    return cast(float | None, mpv_get(machine, "time-pos"))


def await_mpv_position(
    machine: BaseMachine, seconds: float, slack: float = 5, timeout: int = 60
) -> float:
    """The position once it is within `slack` of `seconds`."""

    def near(value: object) -> bool:
        return isinstance(value, (int, float)) and abs(value - seconds) <= slack

    return cast(
        float,
        await_mpv_state(machine, "time-pos", near, f"about {seconds}s", timeout),
    )


def await_mpv_file(machine: BaseMachine, leaving: str | None = None) -> str:
    """The path of the file mpv is playing, once it is one other than `leaving`.

    Waited for until the file is actually playing, since what mpv says about a file's
    tracks is only settled once it has opened it.
    """
    for _ in range(60):
        path = cast(str | None, mpv_get(machine, "path"))
        if path and path != leaving and mpv_position(machine) is not None:
            return path
        machine.sleep(1)
    raise Exception(f"mpv never moved on from {leaving}")


def mpv_tracks(machine: BaseMachine, kind: str) -> list[Track]:
    """The playing file's tracks of one kind: `video`, `audio` or `sub`."""
    tracks = cast(list[Track], mpv_get(machine, "track-list") or [])
    return [track for track in tracks if track.get("type") == kind]


def mpv_chosen(machine: BaseMachine, kind: str) -> Track | None:
    """The track of one kind mpv is playing, if it is playing one."""
    chosen = [track for track in mpv_tracks(machine, kind) if track.get("selected")]
    return chosen[0] if chosen else None


def await_mpv_chosen(
    machine: BaseMachine, kind: str, title: str | None, timeout: int = 30
) -> None:
    """Wait until mpv plays the track of this kind with this title, or none if None."""
    chosen: Track | None = None
    for _ in range(timeout):
        chosen = mpv_chosen(machine, kind)
        if (chosen.get("title") if chosen else None) == title:
            return
        machine.sleep(1)
    raise Exception(f"mpv never played {kind} {title}: it has {chosen}")


def mpv_playlist(machine: BaseMachine) -> list[Entry]:
    """What mpv was actually handed, in order.

    The player's own record rather than the server's, which is what makes it worth
    asserting separately: a queue the server built correctly is still no use if it never
    reached mpv, and the entries before the playing one get there by a different route
    from the ones after it.
    """
    playlist = mpv_get(machine, "playlist")
    if playlist is None:
        raise Exception("mpv would not say what its playlist is")
    return cast(list[Entry], playlist)


def await_mpv_playlist(
    machine: BaseMachine, count: int, position: int, timeout: int = 120
) -> list[Entry]:
    """mpv's playlist once it holds `count` entries with the chosen one at `position`.

    A queue is filled behind playback that has already started: the file being watched is
    handed over first and the rest of the season arrives around it one command at a time,
    so a playlist part way through being built is expected rather than wrong and has to be
    waited for rather than sampled.

    The chosen one is found by mpv's own entry id, which is handed out in the order
    entries were created - so the lowest belongs to the file mpv was launched on, whatever
    it has since been shuffled to. That is the question worth asking here: were the
    earlier episodes put in front of the one already playing, or only after it - and is
    it still the one playing, since mpv told of an earlier entry before it has started
    on its first plays that one instead.
    """
    playlist: list[Entry] = []
    for _ in range(timeout // 2):
        playlist = mpv_playlist(machine)
        if len(playlist) >= count:
            first = min(range(len(playlist)), key=lambda i: playlist[i]["id"])
            if first == position and playlist[first].get("current"):
                return playlist
        machine.sleep(2)
    raise Exception(
        f"mpv settled on {json.dumps(playlist)}, which is not {count} entries "
        + f"with the chosen one at {position}, playing"
    )
