# Setting plexmpv up and looking inside the mpv it starts.
#
# Nothing in here knows which server plexmpv is pointed at, or how a controller reaches
# it - that differs by server, so it is the backend's to say. What is here is the part
# that does not change: the unit, the config file it reads, and mpv, whose own view of
# what it was handed is the one thing every backend can be checked against the same way.
#
# Read by every suite via `builtins.readFile`, so these are plain functions over a test
# driver `Machine` rather than anything that needs importing.

import json
from typing import TypedDict, cast

HOME = "/home/alice/.config/plexmpv"


class Entry(TypedDict):
    """One entry of mpv's playlist, as much of it as anything here reads."""

    filename: str
    # Handed out in the order entries were made, never reused.
    id: int


class Reply(TypedDict, total=False):
    """A line from mpv's ipc socket. Events arrive on it too, and carry no `data`."""

    data: list[Entry]


def write_config(machine: BaseMachine, config: dict[str, object]) -> None:
    """Leave behind the cached connection that signing in would have left.

    `plexmpv login` is an interactive flow against an account service that a test VM
    cannot reach, and the only part of it that matters here is the file it writes.
    """
    machine.succeed(f"mkdir -p {HOME}")
    machine.succeed(
        f"cat > {HOME}/config.json << 'EOF'\n" + json.dumps(config, indent=2) + "\nEOF"
    )
    machine.succeed("chown -R alice:users /home/alice/.config")


def start_player(machine: BaseMachine) -> None:
    machine.wait_for_unit("user@1000.service")
    user = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user {}'"
    machine.succeed(user.format("start plexmpv"))


def await_mpv(machine: BaseMachine) -> None:
    machine.wait_until_succeeds("pgrep -x mpv", timeout=60)


def await_no_mpv(machine: BaseMachine) -> None:
    machine.wait_until_fails("pgrep -x mpv", timeout=60)


def mpv_cmdline(machine: BaseMachine) -> str:
    return machine.succeed("tr '\\0' ' ' < /proc/$(pgrep -x mpv)/cmdline")


def mpv_socket(machine: BaseMachine) -> str:
    """Where mpv is listening, taken from mpv rather than guessed at.

    Read out of the running process and then reached through its own view of the
    filesystem: the path is whatever plexmpv chose, and a unit given a private `/tmp`
    would put it somewhere the test's own `/tmp` does not reach.
    """
    pid = machine.succeed("pgrep -x mpv").split()[0]
    arguments = machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/cmdline").splitlines()
    for argument in arguments:
        if argument.startswith("--input-ipc-server="):
            return f"/proc/{pid}/root{argument.split('=', 1)[1]}"
    raise Exception(f"mpv was started without an ipc socket: {arguments}")


def mpv_playlist(machine: BaseMachine) -> list[Entry]:
    """What mpv was actually handed, in order.

    The player's own record rather than the server's, which is what makes it worth
    asserting separately: a queue the server built correctly is still no use if it never
    reached mpv, and the entries before the playing one get there by a different route
    from the ones after it.
    """
    ask = json.dumps({"command": ["get_property", "playlist"]})
    socket = mpv_socket(machine)
    # mpv opens its socket a moment after starting rather than with it, so a first
    # connection that arrives too early is expected rather than a failure.
    answer = machine.wait_until_succeeds(
        f"echo '{ask}' | socat -T2 - UNIX-CONNECT:{socket}", timeout=30
    )
    for line in answer.splitlines():
        parsed = cast(Reply, json.loads(line))
        if "data" in parsed:
            return parsed["data"]
    raise Exception(f"mpv would not say what its playlist is: {answer}")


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
    earlier episodes put in front of the one already playing, or only after it.
    """
    playlist: list[Entry] = []
    for _ in range(timeout // 2):
        playlist = mpv_playlist(machine)
        if len(playlist) >= count:
            first = min(range(len(playlist)), key=lambda i: playlist[i]["id"])
            if first == position:
                return playlist
        machine.sleep(2)
    raise Exception(
        f"mpv settled on {json.dumps(playlist)}, which is not {count} entries "
        + f"with the chosen one at {position}"
    )
