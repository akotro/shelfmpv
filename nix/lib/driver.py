import json
from collections.abc import Callable
from typing import Required, TypedDict, cast

CONFIG = "/home/alice/.config/shelfmpv/config.json"
STATE = "/home/alice/.local/state/shelfmpv/state.json"


class Entry(TypedDict, total=False):
    filename: Required[str]
    id: Required[int]
    current: bool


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


def write_json(machine: BaseMachine, path: str, data: dict[str, object]) -> None:
    machine.succeed(f"mkdir -p $(dirname {path})")
    machine.succeed(f"cat > {path} << 'EOF'\n" + json.dumps(data, indent=2) + "\nEOF")
    machine.succeed("chown -R alice:users /home/alice")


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
    """Reached through mpv's own root: a unit given a private `/tmp` puts the socket
    somewhere the test's own `/tmp` does not reach.
    """
    pid = machine.succeed("pgrep -x mpv").split()[0]
    arguments = machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/cmdline").splitlines()
    for argument in arguments:
        if argument.startswith("--input-ipc-server="):
            return f"/proc/{pid}/root{argument.split('=', 1)[1]}"
    raise Exception(f"mpv was started without an ipc socket: {arguments}")


def mpv_ask(machine: BaseMachine, *command: object) -> Reply:
    ask = json.dumps({"command": list(command), "request_id": 1})
    socket = mpv_socket(machine)
    answer = machine.wait_until_succeeds(
        # Its socket is there before mpv is ready to answer, so silence is asked again.
        f"echo '{ask}' | socat -t5 -T5 - UNIX-CONNECT:{socket} | grep request_id",
        timeout=60,
    )
    for line in answer.splitlines():
        parsed = cast(Reply, json.loads(line))
        if parsed.get("request_id") == 1:
            return parsed
    raise Exception(f"mpv would not answer {command}: {answer}")


def mpv_get(machine: BaseMachine, name: str) -> object:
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
    """A controller's commands are carried out after the request is answered, so what
    they did is waited for.
    """
    value: object = None
    for _ in range(timeout):
        value = mpv_get(machine, name)
        if test(value):
            return value
        machine.sleep(1)
    raise Exception(f"mpv's {name} never became {wanted}: it is {value}")


def mpv_position(machine: BaseMachine) -> float | None:
    return cast(float | None, mpv_get(machine, "time-pos"))


def await_mpv_position(
    machine: BaseMachine, seconds: float, slack: float = 5, timeout: int = 60
) -> float:
    def near(value: object) -> bool:
        return isinstance(value, (int, float)) and abs(value - seconds) <= slack

    return cast(
        float,
        await_mpv_state(machine, "time-pos", near, f"about {seconds}s", timeout),
    )


def await_mpv_file(machine: BaseMachine, leaving: str | None = None) -> str:
    """Waited for until the file is actually playing: what mpv says about a file's
    tracks is only settled once it has opened it.
    """
    for _ in range(60):
        path = cast(str | None, mpv_get(machine, "path"))
        if path and path != leaving and mpv_position(machine) is not None:
            return path
        machine.sleep(1)
    raise Exception(f"mpv never moved on from {leaving}")


def mpv_tracks(machine: BaseMachine, kind: str) -> list[Track]:
    tracks = cast(list[Track], mpv_get(machine, "track-list") or [])
    return [track for track in tracks if track.get("type") == kind]


def mpv_chosen(machine: BaseMachine, kind: str) -> Track | None:
    chosen = [track for track in mpv_tracks(machine, kind) if track.get("selected")]
    return chosen[0] if chosen else None


def await_mpv_chosen(
    machine: BaseMachine, kind: str, title: str | None, timeout: int = 30
) -> None:
    chosen: Track | None = None
    for _ in range(timeout):
        chosen = mpv_chosen(machine, kind)
        if (chosen.get("title") if chosen else None) == title:
            return
        machine.sleep(1)
    raise Exception(f"mpv never played {kind} {title}: it has {chosen}")


def mpv_playlist(machine: BaseMachine) -> list[Entry]:
    playlist = mpv_get(machine, "playlist")
    if playlist is None:
        raise Exception("mpv would not say what its playlist is")
    return cast(list[Entry], playlist)


def await_mpv_playlist(
    machine: BaseMachine, count: int, position: int, timeout: int = 120
) -> list[Entry]:
    """A queue is filled behind playback that has already started, so a part-built
    playlist is expected and waited for rather than sampled. The chosen one is found
    by mpv's own entry id, handed out in creation order, so the lowest belongs to the
    file mpv was launched on: were the earlier episodes put in front of it or only
    after it - and mpv, told of an earlier entry before it has started, plays that one
    instead.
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
