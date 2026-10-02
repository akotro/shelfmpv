# shelfmpv

A terminal UI for browsing Plex or Jellyfin and playing it in mpv, with watch progress
reported back to the server.

## Features

- A home screen with the same shelves the server's own apps show, then library sections
  down through shows, seasons and episodes. See [the home screen](#the-home-screen) for
  who decides what those shelves are.
- Direct play in mpv, resuming where you left off.
- Progress reported to the server while watching, and on pause, seek and exit.
- Audio and subtitle tracks start on what the server remembered, and track changes in mpv
  are told to it. Plex remembers a choice against the file, for every app; Jellyfin
  remembers it for you, if your Jellyfin playback settings ask it to.
- Whole season loaded into mpv's playlist, so `<` and `>` and autoplay do not restart
  the player between episodes.
- Gapless music: picking a track queues the rest of the album.
- Playlists, listed from the home screen and paged through like anything else. Playing
  something out of one follows the playlist, not the album or season it came from.
- Mark watched and unwatched from the list.
- What is playing on the server, from the first row of the home screen. The list updates
  itself, and selecting a session says who is watching, on what, and how far in:
  `kotro · shelfmpv on keiko · playing · 2:59 / 4:55`.
- Details say what the file actually is, not just how big:
  `3840x2160  1.78:1  24p  DoVi/HDR10+  hevc 10-bit  truehd 7.1 Atmos  mkv  18.3 GiB  66.8 Mbps`,
  and for music what a listener would ask: `flac 24-bit 96 kHz stereo  85.4 MiB  3037 kbps`.
  An album is not a file, so it says what its tracks turn out to be, where they all agree.
  Listings describe an item only in part, so the rest is fetched in the background.
- Intros and credits are skippable: mpv says so, and seeking forward steps over them. See
  [skipping](#skipping-intros-and-credits) for where the server learns where they are.
- Screens keep up with the server on their own, so a scan finishing or someone else
  finishing an episode lands without a keypress.
- Acts as a cast target for phones, other apps and the web UI, Plex's or Jellyfin's.
- Mouse support: the wheel scrolls, clicks select and open, the header trail clicks back.
  Reporting takes drag-select away; shift-drag or `--no-mouse` gets it back.
- Headless mode with no terminal UI at all.
- Picture quality is yours to pick: the file itself, or a ceiling the server converts down
  to. Changing it while something is playing picks up where you were.

One server at a time, though a Plex account and any number of Jellyfin servers can all be
signed in at once and switched between.

## Requirements

`mpv` on your `PATH`. It is deliberately not pinned by the flake, so shelfmpv uses the
mpv you have configured.

To be cast to from Plex, shelfmpv needs inbound UDP `32412` and TCP `32500`. Jellyfin
needs no ports: its controllers reach shelfmpv through the server, over the connection
shelfmpv already holds.

```nix
networking.firewall.allowedUDPPorts = [ 32412 ];
networking.firewall.allowedTCPPorts = [ 32500 ];
```

## Install

```
nix run git+https://git.akotro.dev/akotro/shelfmpv.git
```

Or add the flake's `packages.default` to your configuration.

```
shelfmpv.url = "git+https://git.akotro.dev/akotro/shelfmpv";

# ...

environment.systemPackages = [
    inputs.shelfmpv.packages.${pkgs.stdenv.hostPlatform.system}.default
];
```

To hack on it:

```
nix develop
cargo test
```

`nix flake check`, or `nix-fast-build`, builds the package and runs the test suite.

## Getting started

For Plex:

```
shelfmpv login plex          # sign in to plex.tv with a PIN
shelfmpv servers             # see what this account can reach
shelfmpv use-server <name>
shelfmpv                     # open the TUI
```

For Jellyfin:

```
shelfmpv login jellyfin https://jellyfin.example.org
shelfmpv
```

Leave the address out and shelfmpv looks for servers on the local network. Signing in
shows a QuickConnect code to enter in any Jellyfin app already signed in, or asks for a
name and password where the server has QuickConnect turned off. `--user` signs in with a
password straight away, and `--user` with `--api-key` uses a key made in the server's
dashboard. Signing in to a Jellyfin server also puts it in use.

`shelfmpv servers` lists everything signed in to, `shelfmpv use-server` switches between
any of it, and `shelfmpv login` on its own signs in again to whichever is in use.

Tokens, the server in use and the last known address are stored in `shelfmpv/config.json`
in your platform's config directory. If a Plex server's address stops answering, shelfmpv
rediscovers it.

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
| `w` / `u`         | mark watched / unwatched        |
| `r`               | refresh this screen             |
| `tab`             | switch server                   |
| `Q`               | picture quality                 |
| `L`               | logs                        |
| `<` / `>`         | previous / next episode (in mpv)|
| `space`           | play / pause (in mpv)           |
| `?`               | show keys                       |
| `q`               | quit                            |

`tab` lists the Plex account's servers and every Jellyfin server signed in to, marking the
one in use, which is also named in the top right. Casting follows a switch: shelfmpv leaves Plex's cast menus when switching to
Jellyfin, and joins them again when switching back.

## Command line

The same client without the UI, for scripting.

| Command      | Does                                         |
| ------------ | -------------------------------------------- |
| `login`      | sign in to plex.tv or to a Jellyfin server    |
| `logout`     | forget the sign-in for the server in use      |
| `servers`    | list every server signed in to or reachable   |
| `use-server` | choose a server, by name or identifier        |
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
| the mouse           | `--mouse`/`--no-mouse`     | `PLEXMPV_MOUSE`    | on                  |
| log filter          | `--log`                    | `PLEXMPV_LOG`      | `warn`              |
| where logs go       | `--log-file`               | `PLEXMPV_LOG_FILE` | file in state dir   |

Extra arguments are handed to mpv after shelfmpv's own, so yours win:

```
shelfmpv --mpv-arg --vo=gpu-next --mpv-arg --profile=fast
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
  "mouse": false,
  "log": "shelfmpv=debug",
  "log_file": "/tmp/shelfmpv.log"
}
```

### The home screen

On Plex, what home holds is the server's to decide: shelfmpv asks it which shelves belong
there and shows them in the order it gives, so home looks like it does in any other Plex
client. Jellyfin leaves home to its apps, so shelfmpv lays it out the way they do: Continue
Watching, Next Up, then what is new in each library, leaving out any library your Jellyfin
settings keep out of Latest. The library list goes underneath either way.

`hide_shelves` is the one say you keep over that. On Plex, name a shelf the way the server
names it, which you can read off the server directly:

```
shelfmpv raw /hubs/promoted | grep -E 'title|context'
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

Jellyfin's shelves are shelfmpv's own, so their names are too:

| shelf | name it by |
|---|---|
| Continue Watching | `continue`, or `home.continue` as on Plex |
| Next Up | `nextup` |
| Latest in a library | `latest.` then the library's name, `latest.movies`, or its id |

`PLEXMPV_HIDE_SHELVES` takes a comma separated list; `--hide-shelf` takes one at a time and
may be repeated.

On Deck is hidden to begin with: it holds the next unwatched episode of a show being
watched, which is most of what Continue Watching already shows. Jellyfin's Next Up is not
hidden, since Jellyfin's Continue Watching holds only what was left part way through. Naming any shelf at all
replaces that default rather than adding to it, so `[]` is how On Deck is asked back:

```json
{ "hide_shelves": [] }
```

### Picture quality

`original` plays the file as it is, and is what you get unless told otherwise. Anything
else is a ceiling, and the server converts on the way out to fit under it:

```
original   20 Mbps   12 Mbps   8 Mbps   4 Mbps   3 Mbps   2 Mbps   1.5 Mbps   720 kbps
```

Written as it reads, give or take spacing and case: `4 Mbps`, `4mbps` and `4000` are the
same rung. A rate that is not on the ladder is refused at startup rather than rounded to
one nobody asked for.

`Q` opens the ladder from anywhere and marks what is in force. Picking a different rung
while something is playing starts it again from the point you had reached - a conversion is
settled when it is asked for, so changing one means asking for another.

Two things to know before turning it on:

- A conversion carries only the tracks asked for, so switching audio or subtitle track
  in mpv itself does nothing useful. Pick them from a controller (the Plex or Jellyfin
  app) instead: the server is asked for a new conversion, and playback carries on from
  the same point after a moment. A subtitle inside the file is painted into the picture
  by the server, or on Jellyfin, where it is text, handed over as a file of its own.
  Sidecar subtitles are unaffected: mpv fetches those itself and lays them over whatever
  it is playing.
- Converting is work your server does, for as long as you watch. `original` asks nothing
  of it.

Music ignores the setting: the rungs are video bitrates and resolutions, so an album always
plays as the file it is.

### Seeing what is in force

Defaults live in the program rather than in your config file, so a later version can
improve one without older installs being stuck. Nothing on disk says what they are, so
ask:

```
shelfmpv config
```

```
config file  /home/you/.config/shelfmpv/config.json
server       https://192-168-1-10.<hash>.plex.direct:32400

hide_shelves       home.ondeck                                 default
log                warn                                        default
log_file           /home/you/.local/state/shelfmpv/shelfmpv.log  default
mpv                mpv                                         default
posters            on                                          default
cast.enabled       on                                          default
cast.name          your-machine                                default
cast.port          32500                                       default
```

Everything is listed, casting included. Tokens are the one thing never printed, though they
live in the same file.

The last column is the point: an override that is not taking looks exactly like one that
was never written, and this says which layer had the last word. It respects whatever you
pass it, so `shelfmpv config --cast-port 32599` shows that flag winning.

### Skipping intros and credits

Where the server has found an intro or credits, mpv shows `Seek forward to skip intro`
while it plays; seeking forward during it jumps to the end instead of seeking. No key is
taken over, so whatever you have bound to seek still does exactly what it did. Each marker
is stepped over once, so seeking back into one to watch it works.

`skip_intro_always` skips intros with no keypress. There is deliberately no equivalent for
credits: they run to the last millisecond of the file, so skipping them ends it, and mpv
then does whatever it normally does at the end of a file.

Plex finds intros and credits itself, in its scheduled maintenance, where its settings ask
it to. Jellyfin finds none on its own: it knows where they are only from a plugin that
marks them, such as Intro Skipper, and only from 10.10 on. A server that knows of none
plays everything straight through.

## Logs

A line printed to the terminal lands on top of the frame and stays there, so the browsing
session writes its logs to a file and keeps the recent ones to hand. `L` shows them,
newest at the bottom, scrolled with `j`/`k` and closed with `esc`, `q` or `L` again. A
warning that arrives while you are elsewhere is announced in the top right (`⚠ 1 L`) until
you have looked.

The file is `shelfmpv.log` in this machine's state directory, and `shelfmpv config` says
exactly where. `--log-file` points it somewhere else, `--log-file -` puts the logs back on
stderr for redirecting yourself, and `--log-file off` keeps them in memory for the pane
only. It is appended to, so the last run is still there to read, and started again once it
has grown past 8 MiB.

The other commands print to the terminal anyway and always use stderr, `serve` included,
so the NixOS service's logs stay in the journal:

```
journalctl --user -u shelfmpv -f
```

```
shelfmpv --log shelfmpv=debug                  # and press L
shelfmpv --log shelfmpv=debug --log-file - 2>/tmp/shelfmpv.log
```

## Casting

shelfmpv is castable unless told otherwise.

On Jellyfin it offers itself through the server it is signed in to, and shows in the cast
menu of Jellyfin apps signed in as you for as long as it runs. Only the first two settings
below apply there, and no port has to be open. The rest of this section is Plex's: there
shelfmpv runs a cast target of its own, which controllers connect to directly.

| Setting      | Command line        | Environment              | Default                       |
| ------------ | ------------------- | ------------------------ | ----------------------------- |
| on or off    | `--no-cast`         | `PLEXMPV_CAST`           | on                            |
| name         | `--cast-name`       | `PLEXMPV_CAST_NAME`      | this machine's hostname       |
| bind address | `--cast-bind`       | `PLEXMPV_CAST_BIND`      | `0.0.0.0`                     |
| port         | `--cast-port`       | `PLEXMPV_CAST_PORT`      | `32500`                       |
| interface    | `--cast-interface`  | `PLEXMPV_CAST_INTERFACE` | whichever the routing table picks |

`--cast-port 0` takes any free port and announces it. `--cast-interface` picks the
address to be discovered on, for machines on more than one network. Plex controllers
currently driving the player are named in the header. Jellyfin passes commands on without
saying whose they are, so there is no name to show.

### Ports

| port | direction | what for |
| --- | --- | --- |
| TCP 32500 | inbound | the control server controllers connect to (`--cast-port`) |
| UDP 32412 | inbound | discovery searches from servers and controllers |
| UDP 32413 | outbound | announcing ourselves - needs no inbound rule |

Both inbound ports have to be open on the machine running shelfmpv. If they are not, it
still appears in cast menus, because announcing only goes outward - but nothing can reach
it, and a controller fails with a playback error after a long pause.

shelfmpv announces itself once a minute, both to the discovery group and directly to the
server it is pointed at. The direct announcement is what makes it work where multicast
does not arrive - a server inside a container's network namespace, or a wireless network
whose access point does not carry multicast to the wired side. For that to reach a
containerised server, UDP port 32413 has to be published to it.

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

`shelfmpv serve` runs the player with no terminal UI. Everything is chosen from a phone,
another Plex or Jellyfin app, or the web UI. Ctrl-C or SIGTERM stops it, reporting progress on the
way out.

```
shelfmpv serve
```

## NixOS module

The flake exports a module that runs the cast target as a service and opens the ports it
needs.

```nix
{
  imports = [ inputs.shelfmpv.nixosModules.default ];

  services.shelfmpv = {
    enable = true;
    cast.name = "living room";
  };
}
```

It is a **user** service, bound to `graphical-session.target`: playing something opens an
mpv window, so it has to belong to a session with a screen to draw on. It reads the same
`~/.config/shelfmpv/config.json` the terminal UI does, so sign in once with
`shelfmpv login plex` or `shelfmpv login jellyfin` before starting it - until then the service fails and retries.

| Option | Default | What it does |
| --- | --- | --- |
| `enable` | `false` | |
| `package` | this flake's | the shelfmpv to run |
| `mpv` | `pkgs.mpv` | the player package - a user service has no login shell's `PATH` |
| `mpvArgs` | `[ ]` | extra arguments to hand mpv |
| `openFirewall` | `false` | open TCP `cast.port` and UDP 32412, which only Plex casting uses |
| `logFilter` | `null` | for example `"shelfmpv=debug"` |
| `extraArgs` | `[ ]` | appended to the command line verbatim |
| `cast.name` | hostname | the name shown in cast menus |
| `cast.port` | `32500` | the port controllers send commands to |
| `cast.bind` | `"0.0.0.0"` | the address to accept commands on |
| `cast.interface` | `null` | the interface to be discovered on |

`openFirewall` is off by default, following the usual NixOS convention, but is worth
turning on for Plex: the failure when the ports are shut reads like anything but a firewall (see
[Ports](#ports)).

## Hacking

[ARCHITECTURE.md](ARCHITECTURE.md) covers the module layout and code structure.

```
just test        # the rust suite
nix flake check  # that, plus three vm tests that cast a real video into a real mpv
```

One vm test plays out of a stub server that records what it is sent, so a timeline report
can be asserted exactly. The other two play out of Plex Media Server and Jellyfin
themselves, which show only their side effects but will reject anything malformed - the
only tests that say the wire format is right rather than merely self-consistent.

Both need a builder offering the `kvm` and `nixos-test` system features. Plex Media Server
is unfree, and the flake allows that for its one check rather than everywhere.

The two real servers are driven the way a phone would drive them: play, pause, seek, skip,
add to the queue, pick tracks - in the file as it is and in a conversion of it - and each
asked afterwards what it thinks happened: where to resume, what was watched, what is
playing.

## License

[LICENSE](LICENSE)
