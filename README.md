# plexmpv

A terminal UI for browsing Plex and playing it in mpv, with watch progress reported
back to Plex.

## Features

- A home screen the server arranges, the same shelves its own apps show, then library
  sections down through shows, seasons and episodes.
- Direct play in mpv, resuming where you left off.
- Progress reported to Plex while watching, and on pause, seek and exit.
- Audio and subtitle tracks start on what Plex remembered, and track changes in mpv are
  written back.
- Whole season loaded into mpv's playlist, so `<` and `>` and autoplay do not restart
  the player between episodes.
- Gapless music: picking a track queues the rest of the album.
- Playlists, listed from the home screen and paged through like anything else. Playing
  something out of one follows the playlist, not the album or season it came from.
- Mark watched and unwatched from the list.
- What is playing on the server, from the first row of the home screen. The list updates
  itself while you are looking at it, and selecting a session says who is watching, on what,
  and how far in they are: `kotro · plexmpv on keiko · playing · 2:59 / 4:55`.
- Details say what the file actually is, not just how big:
  `3840x2160  1.78:1  24p  DoVi/HDR10+  hevc 10-bit  truehd 7.1 Atmos  mkv  18.3 GiB  66.8 Mbps`,
  and for music what a listener would ask: `flac 24-bit 96 kHz stereo  85.4 MiB  3037 kbps`.
  An album is not a file, so it says what its tracks turn out to be, where they all agree.
  Most listings describe an item only in part, so the rest of whatever is selected is
  fetched in the background and the panel says the same things wherever you got there from.
- Intros and credits are skippable: mpv says so, and seeking forward steps over them.
- Screens keep up with the server on their own, so a scan finishing or someone else
  finishing an episode lands without a keypress.
- Acts as a cast target for phones, other Plex apps and the web UI.
- Headless mode with no terminal UI at all.
- Picture quality is yours to pick: the file itself, or a ceiling the server converts down
  to. Changing it while something is playing picks up where you were.

One server at a time.

## Requirements

`mpv` on your `PATH`. It is deliberately not pinned by the flake, so plexmpv uses the
mpv you have configured.

To be cast to, plexmpv needs inbound UDP `32412` and TCP `32500`:

```nix
networking.firewall.allowedUDPPorts = [ 32412 ];
networking.firewall.allowedTCPPorts = [ 32500 ];
```

## Install

```
nix run git+https://git.akotro.dev/akotro/plexmpv.git
```

Or add the flake's `packages.default` to your configuration.

```
plexmpv.url = "git+https://git.akotro.dev/akotro/plexmpv";

# ...

environment.systemPackages = [
    inputs.plexmpv.packages.${pkgs.stdenv.hostPlatform.system}.default
];
```

To hack on it:

```
nix develop
cargo test
```

`nix flake check`, or `nix-fast-build`, builds the package and runs the test suite.

## Getting started

```
plexmpv login       # sign in to plex.tv with a PIN
plexmpv servers     # see what this account can reach
plexmpv use-server <name>
plexmpv             # open the TUI
```

The token, server choice and last known address are stored in `plexmpv/config.json` in
your platform's config directory. If the address stops answering, plexmpv rediscovers
it.

## Keys

| Key               | Does                            |
| ----------------- | ------------------------------- |
| `j` / `k`         | move down / up                  |
| `ctrl-d`/`ctrl-u` | move by ten                     |
| `g` / `G`         | first / last row                |
| `enter`, `l`      | play, or open a show or shelf   |
| `esc`, `h`        | clear filter, then go back      |
| `/`               | filter rows on screen           |
| `f`               | search the whole library        |
| `s`               | order the library by            |
| `F`               | narrow the library to           |
| `i`               | jump to a letter                |
| `w`               | toggle watched                  |
| `r`               | refresh this screen             |
| `tab`             | switch server                   |
| `Q`               | picture quality                 |
| `L`               | logs                        |
| `<` / `>`         | previous / next episode (in mpv)|
| `space`           | play / pause (in mpv)           |
| `?`               | show keys                       |
| `q`               | quit                            |

## Command line

The same client without the UI, for scripting.

| Command      | Does                                         |
| ------------ | -------------------------------------------- |
| `login`      | sign in to plex.tv via the PIN flow           |
| `logout`     | discard the stored token and server selection |
| `servers`    | list servers reachable by this account        |
| `use-server` | choose a server, by name or machine identifier|
| `sections`   | list library sections                         |
| `browse`     | list items in a section                       |
| `item`       | show one item, including media parts          |
| `children`   | seasons of a show, episodes of a season       |
| `continue`   | Continue Watching                             |
| `recent`     | recently added                                |
| `search`     | search the library                            |
| `raw`        | GET any server path and pretty-print the JSON |
| `config`     | show every setting and which layer decided it |
| `serve`      | run headless, with no terminal UI             |

## Settings

Config file, then environment, then command line. Later wins, setting by setting. A
value that cannot be used is refused at startup rather than ignored.

| Setting             | Command line               | Environment        | Default             |
| ------------------- | -------------------------- | ------------------ | ------------------- |
| config file         | `--config`                 | `PLEXMPV_CONFIG`   | platform config dir |
| player              | `--mpv`                    | `PLEXMPV_MPV`      | `mpv` from path     |
| extra mpv arguments | `--mpv-arg` (repeat)       | `PLEXMPV_MPV_ARGS` | none                |
| artwork             | `--posters`/`--no-posters` | `PLEXMPV_POSTERS`  | on                  |
| offer to skip intros | `--skip-intro`/`--no-skip-intro` | `PLEXMPV_SKIP_INTRO` | on          |
| skip intros unasked | `--skip-intro-always`/`--no-skip-intro-always` | `PLEXMPV_SKIP_INTRO_ALWAYS` | off |
| offer to skip credits | `--skip-credits`/`--no-skip-credits` | `PLEXMPV_SKIP_CREDITS` | on |
| hide a home shelf   | `--hide-shelf` (repeat)    | `PLEXMPV_HIDE_SHELVES` | on deck         |
| picture quality     | `--quality`                | `PLEXMPV_QUALITY`  | `original`          |
| log filter          | `--log`                    | `PLEXMPV_LOG`      | `warn`              |
| where logs go       | `--log-file`               | `PLEXMPV_LOG_FILE` | file in state dir   |

Extra arguments are handed to mpv after plexmpv's own, so yours win:

```
plexmpv --mpv-arg --vo=gpu-next --mpv-arg --profile=fast
```

`PLEXMPV_MPV_ARGS` splits on whitespace; an argument containing a space needs
`--mpv-arg`. In the config file these sit at the top level:

```json
{
  "mpv": "/run/current-system/sw/bin/mpv",
  "mpv_args": ["--vo=gpu-next"],
  "posters": false,
  "skip_intro_always": true,
  "hide_shelves": ["home.ondeck"],
  "log": "plexmpv=debug",
  "log_file": "/tmp/plexmpv.log"
}
```

### The home screen

What home holds is the server's to decide: plexmpv asks it which shelves belong there and
shows them in the order it gives, so home looks like it does in any other Plex client. The
library list goes underneath.

`hide_shelves` is the one say you keep over that. Name a shelf the way the server names it,
which you can read off the server directly:

```
plexmpv raw /hubs/promoted | grep -E 'title|context'
```

Either the `hubIdentifier` or the `context` works, and `context` may be written without its
`hub.` prefix. Prefer that form: a per-library shelf has the library's number in its
identifier — `movie.recentlyadded.1` — which changes when libraries are added or removed,
while `movie.recentlyadded` does not. Names are matched ignoring case and surrounding
spaces.

| shelf | name it by |
|---|---|
| Continue Watching | `home.continue` |
| On Deck | `home.ondeck` |
| Recently Added in a library | `movie.recentlyadded`, `tv.recentlyadded`, `music.recent.added`, `video.recent` |
| Recent Playlists | `home.playlists` |

`PLEXMPV_HIDE_SHELVES` takes a comma separated list; `--hide-shelf` takes one at a time and
may be repeated.

On Deck is hidden to begin with. It holds the next unwatched episode of a show being
watched, which is most of what Continue Watching already shows, so the two shelves largely
repeat each other. Naming any shelf at all replaces that rather than adding to it, so an
explicit list is also how On Deck is asked back:

```json
{ "hide_shelves": [] }
```

That is the difference between absent and empty: absent takes the default, `[]` asks for
every shelf the server offers.

### Picture quality

`original` plays the file as it is, which is what plexmpv has always done and what it does
unless told otherwise. Anything else is a ceiling, and the server converts on the way out
to fit under it:

```
original   20 Mbps   12 Mbps   8 Mbps   4 Mbps   3 Mbps   2 Mbps   1.5 Mbps   720 kbps
```

Written as it reads, give or take spacing and case: `4 Mbps`, `4mbps` and `4000` are the
same rung. A rate that is not on the ladder is refused at startup rather than rounded to
one nobody asked for.

`Q` opens the ladder from anywhere and marks what is in force. Picking a different rung
while something is playing starts it again from the point you had reached - a conversion is
settled when it is asked for, so changing one means asking for another.

Two things are worth knowing before turning it on:

- A subtitle inside the file is painted into the picture by the server, because a
  conversion throws the original track numbering away. Changing subtitle track is then a
  restart rather than a keypress in mpv. Sidecar subtitles are unaffected: mpv fetches
  those itself and lays them over whatever it is playing.
- Converting is work your server does, for as long as you watch. `original` asks nothing
  of it.

Music ignores the setting: the rungs are video bitrates and resolutions, so an album always
plays as the file it is.

### Seeing what is in force

Defaults live in the program rather than being written into your config file, so that a
later version can improve one without everybody who ever ran an older version being stuck
with the old value. Nothing on disk says what they are, so ask:

```
plexmpv config
```

```
config file  /home/you/.config/plexmpv/config.json
server       https://192-168-1-10.<hash>.plex.direct:32400

hide_shelves       home.ondeck                                 default
log                warn                                        default
log_file           /home/you/.local/state/plexmpv/plexmpv.log  default
mpv                mpv                                         default
posters            on                                          default
cast.enabled       on                                          default
cast.name          your-machine                                default
cast.port          32500                                       default
```

Everything is listed, casting included. Tokens are the one thing never printed, though they
live in the same file.

The last column is the point. Settings are layered - config file, then environment, then
command line - and an override that is not taking looks exactly like one that was never
written. This says which of the four had the last word, so it answers both questions at
once. It respects whatever you pass it, so `plexmpv config --cast-port 32599` shows that
flag winning.

Where the server has found an intro or credits, mpv shows `Seek forward to skip intro`
while it plays; seeking forward during it jumps to the end instead of seeking. No key is
taken over, so whatever you have bound to seek still does exactly what it did. Each marker
is stepped over once, so seeking back into one to watch it works.

`skip_intro_always` skips intros with no keypress. There is deliberately no equivalent for
credits: they run to the last millisecond of the file, so skipping them ends it, and mpv
then does whatever it normally does at the end of a file.

## Logs

While the TUI owns the screen, a line printed to the terminal lands on top of the frame
and stays there, so the browsing session writes its logs to a file and keeps the recent
ones to hand. `L` shows them, newest at the bottom, scrolled with `j`/`k` and closed with
`esc`, `q` or `L` again. A warning that arrives while you are elsewhere is announced in
the top right (`⚠ 1 L`) until you have looked.

The file is `plexmpv.log` in this machine's state directory, and `plexmpv config` says
exactly where. `--log-file` points it somewhere else, `--log-file -` puts the logs back on
stderr for redirecting yourself, and `--log-file off` keeps them in memory for the pane
only. It is appended to, so the last run is still there to read, and started again once it
has grown past 8 MiB.

The other commands print to the terminal anyway and always use stderr, `serve` included, so
the NixOS service's logs stay in the journal:

```
journalctl --user -u plexmpv -f
```

```
plexmpv --log plexmpv=debug                  # and press L
plexmpv --log plexmpv=debug --log-file - 2>/tmp/plexmpv.log
```

## Casting

plexmpv is castable unless told otherwise.

| Setting      | Command line        | Environment              | Default                       |
| ------------ | ------------------- | ------------------------ | ----------------------------- |
| on or off    | `--no-cast`         | `PLEXMPV_CAST`           | on                            |
| name         | `--cast-name`       | `PLEXMPV_CAST_NAME`      | this machine's hostname       |
| bind address | `--cast-bind`       | `PLEXMPV_CAST_BIND`      | `0.0.0.0`                     |
| port         | `--cast-port`       | `PLEXMPV_CAST_PORT`      | `32500`                       |
| interface    | `--cast-interface`  | `PLEXMPV_CAST_INTERFACE` | whichever the routing table picks |

`--cast-port 0` takes any free port and announces it. `--cast-interface` picks the
address to be discovered on, for machines on more than one network. Controllers
currently driving the player are named in the header.

### Ports

| port | direction | what for |
| --- | --- | --- |
| TCP 32500 | inbound | the control server controllers connect to (`--cast-port`) |
| UDP 32412 | inbound | discovery searches from servers and controllers |
| UDP 32413 | outbound | announcing ourselves - needs no inbound rule |

Both inbound ports have to be open on the machine running plexmpv. If they are not, it
still registers itself and still appears in cast menus, because announcing only goes
outward - but nothing can reach it. A controller then fails with a playback error after a
long pause, since a firewall that drops rather than rejects makes an open port and a
closed one look identical until the timeout.

plexmpv announces itself once a minute, both to the discovery group and directly to the
server it is pointed at. The direct announcement is what makes it work on networks where
multicast does not arrive - a server inside a container's network namespace, or a
wireless network whose access point does not carry multicast to the wired side. For that
to reach a containerised server, UDP port 32413 has to be published to it.

In the config file these live under `cast`:

```json
{
  "cast": {
    "name": "workshop",
    "bind": "192.168.1.10",
    "port": 32501
  }
}
```

## Headless

`plexmpv serve` runs the player with no terminal UI. Everything is chosen from a phone,
another Plex app or the web UI. Ctrl-C or SIGTERM stops it, reporting progress on the
way out.

```
plexmpv serve
```

## NixOS module

The flake exports a module that runs the cast target as a service and opens the ports it
needs.

```nix
{
  imports = [ inputs.plexmpv.nixosModules.default ];

  services.plexmpv = {
    enable = true;
    cast.name = "living room";
  };
}
```

It is a **user** service, bound to `graphical-session.target`: playing something opens an
mpv window, so it has to belong to a session with a screen to draw on. It reads the same
`~/.config/plexmpv/config.json` the terminal UI does, so sign in once with `plexmpv login`
before starting it - until then the service fails and retries.

| Option | Default | What it does |
| --- | --- | --- |
| `enable` | `false` | |
| `package` | this flake's | the plexmpv to run |
| `mpv` | `pkgs.mpv` | the player package - a user service has no login shell's `PATH` |
| `mpvArgs` | `[ ]` | extra arguments to hand mpv |
| `openFirewall` | `false` | open TCP `cast.port` and UDP 32412 |
| `logFilter` | `null` | for example `"plexmpv=debug"` |
| `extraArgs` | `[ ]` | appended to the command line verbatim |
| `cast.name` | hostname | the name shown in cast menus |
| `cast.port` | `32500` | the port controllers send commands to |
| `cast.bind` | `"0.0.0.0"` | the address to accept commands on |
| `cast.interface` | `null` | the interface to be discovered on |

`openFirewall` is off by default, following the usual NixOS convention, but is worth
turning on: the failure when the ports are shut reads like anything but a firewall. With
them closed plexmpv still registers itself and still appears in cast menus, because
announcing only goes outward, and playing something then fails with a long pause and a
generic error.

## Hacking

[ARCHITECTURE.md](ARCHITECTURE.md) covers the module layout and code structure.

```
just test        # the rust suite
nix flake check  # that, plus two vm tests that cast a real video into a real mpv
```

One vm test plays out of a stub server that records what it is sent, so the contents of a
timeline report can be asserted exactly. The other plays out of Plex Media Server itself,
which shows only its side effects but will reject anything malformed - it is the only
test that says the wire format is right rather than merely self-consistent.

Both need a builder offering the `kvm` and `nixos-test` system features. Plex Media Server
is unfree, and the flake allows that for its one check rather than everywhere.

## License

[LICENSE](LICENSE)
