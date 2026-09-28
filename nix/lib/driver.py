# Talking to plexmpv, as a controller would.
#
# Nothing in here knows which server plexmpv is pointed at. plexmpv presents the same cast
# surface whatever it is browsing, which is what lets one suite of assertions run against
# every backend: the questions a controller asks are about the player, and the player is
# the part that does not change.
#
# Read by every suite via `builtins.readFile`, so these are plain functions over a test
# driver `Machine` rather than anything that needs importing.

import json
import xml.etree.ElementTree as ElementTree

CAST = "http://localhost:32500"
HOME = "/home/alice/.config/plexmpv"

# Plex's protocol wants a command id that only ever goes up, and a player is entitled to
# ignore one that repeats. Kept here so no caller has to remember it.
_commands = iter(range(1, 10_000))


def write_config(machine, config):
    """Leave behind the cached connection that signing in would have left.

    `plexmpv login` is an interactive flow against an account service that a test VM
    cannot reach, and the only part of it that matters here is the file it writes.
    """
    machine.succeed(f"mkdir -p {HOME}")
    machine.succeed(
        f"cat > {HOME}/config.json << 'EOF'\n" + json.dumps(config, indent=2) + "\nEOF"
    )
    machine.succeed("chown -R alice:users /home/alice/.config")


def start_player(machine):
    machine.wait_for_unit("user@1000.service")
    user = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user {}'"
    machine.succeed(user.format("start plexmpv"))
    machine.wait_for_open_port(32500)


def command(machine, path, **params):
    """One controller command, with the rising command id the protocol asks for."""
    params["commandID"] = next(_commands)
    query = "&".join(f"{k}={v}" for k, v in params.items())
    return machine.succeed(f"curl -sf '{CAST}/player/{path}?{query}'")


def play(machine, key, offset=0):
    command(machine, "playback/playMedia", key=key, offset=offset)
    machine.wait_until_succeeds("pgrep -x mpv", timeout=60)


def stop(machine):
    command(machine, "playback/stop")
    machine.wait_until_fails("pgrep -x mpv", timeout=60)


def timeline(machine, kind="video"):
    """The attributes of one `Timeline` element, as a dict of strings.

    A player publishes one element per media type and controllers read whichever they
    care about, so this picks the one asked for rather than the first.
    """
    document = command(machine, "timeline/poll")
    for line in ElementTree.fromstring(document):
        if line.get("type") == kind:
            return line.attrib
    raise Exception(f"no {kind} timeline in {document}")


def await_timeline(machine, key, kind="video", timeout=60):
    """The timeline once it carries a value for `key`.

    Several of the things a timeline reports are settled after playback starts rather than
    with it - the play queue is built once mpv is already running - so a poll that happens
    to be early is expected rather than a failure.
    """
    for _ in range(timeout // 2):
        line = timeline(machine, kind)
        if line.get(key):
            return line
        machine.sleep(2)
    raise Exception(f"{key} never appeared on the {kind} timeline: {timeline(machine, kind)}")


def mpv_cmdline(machine):
    return machine.succeed("tr '\\0' ' ' < /proc/$(pgrep -x mpv)/cmdline")


def mpv_socket(machine):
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


def mpv_playlist(machine):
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
        parsed = json.loads(line)
        if "data" in parsed:
            return parsed["data"]
    raise Exception(f"mpv would not say what its playlist is: {answer}")


def await_mpv_playlist(machine, count, position, timeout=120):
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
    playlist = []
    for _ in range(timeout // 2):
        playlist = mpv_playlist(machine)
        if len(playlist) >= count:
            first = min(range(len(playlist)), key=lambda i: playlist[i]["id"])
            if first == position:
                return playlist
        machine.sleep(2)
    raise Exception(
        f"mpv settled on {json.dumps(playlist)}, which is not {count} entries "
        f"with the chosen one at {position}"
    )
