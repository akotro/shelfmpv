# shelfmpv

A terminal UI for browsing Plex or Jellyfin and playing it in mpv.

<table>
  <tr>
    <th>Plex</th>
    <th>Jellyfin</th>
  </tr>
  <tr>
    <td width="50%"><a href="screenshots/home-plex.png"><img src="screenshots/home-plex.png" alt="Home on Plex"></a></td>
    <td width="50%"><a href="screenshots/home-jellyfin.png"><img src="screenshots/home-jellyfin.png" alt="Home on Jellyfin"></a></td>
  </tr>
  <tr>
    <td><a href="screenshots/library-plex.png"><img src="screenshots/library-plex.png" alt="A Plex library"></a></td>
    <td><a href="screenshots/library-jellyfin.png"><img src="screenshots/library-jellyfin.png" alt="A Jellyfin library"></a></td>
  </tr>
  <tr>
    <td><a href="screenshots/episodes-plex.png"><img src="screenshots/episodes-plex.png" alt="A season on Plex"></a></td>
    <td><a href="screenshots/episodes-jellyfin.png"><img src="screenshots/episodes-jellyfin.png" alt="A season on Jellyfin"></a></td>
  </tr>
</table>

More in [screenshots](screenshots). The library shown is public domain films, the
1954 *Sherlock Holmes* and the Blender Foundation's open movies (CC BY), with artwork
from Wikimedia Commons.

## Features

- Customisable [home screen](#home-screen) for libraries and shelves.
- Direct play in mpv, resuming where you left off.
- Progress reporting to the server.
- Audio and subtitle track syncing with the server backend.
- Seasons, playlists and albums are loaded into mpv's playlist with gapless playback support.
- Mark watched and unwatched from the list.
- Currently playing dashboard.
- [Skippable](#skipping-intros-and-credits) markers support: mpv shows a prompt and seeking forward confirms the skip.
- Auto refresh
- Acts as a cast target with an optional headless mode.
- Mouse support.
- Transcoding support with selectable quality profiles.
- Switch between different servers across both Plex and Jellyfin

## Requirements

[mpv](https://mpv.io/installation/). The install scripts offer to install it, and the Nix
package brings its own, used only when there is no `mpv` on `PATH` and no `--mpv` given.
Either way mpv reads your own `mpv.conf`.

To be cast to from Plex, shelfmpv needs inbound UDP `32412` and TCP `32500`. Jellyfin
needs no ports: its controllers reach shelfmpv through the server, over the connection
shelfmpv already holds.

```nix
networking.firewall.allowedUDPPorts = [ 32412 ];
networking.firewall.allowedTCPPorts = [ 32500 ];
```

## Install

Linux and macOS:

```
curl -fsSL https://git.akotro.dev/akotro/shelfmpv/raw/branch/main/install.sh | sh
```

Windows, in PowerShell:

```
irm https://git.akotro.dev/akotro/shelfmpv/raw/branch/main/install.ps1 | iex
```

On Linux and Windows this downloads the latest release. macOS has no prebuilt binary yet, so
the script builds it with `cargo install`, which needs [Rust](https://rustup.rs).
`SHELFMPV_INSTALL_DIR` changes where the Linux binary goes, `~/.local/bin` by default.

With Nix:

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

Plex:

```
shelfmpv login plex          # sign in to plex.tv with a PIN
shelfmpv servers             # see what this account can reach
shelfmpv use-server <name>
shelfmpv                     # open the TUI
```

Jellyfin:

```
shelfmpv login jellyfin https://jellyfin.example.org    # sign in with a quick connect code or username and password/api key
shelfmpv
```

`shelfmpv servers` lists everything signed in to, and `shelfmpv use-server` switches
between any of it.

Tokens, the server in use and the last known address are stored in `shelfmpv/config.json`
in your platform's config directory.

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

## Command line commands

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
| `search`     | search the library                            |
| `raw`        | GET any server path and pretty-print the JSON |
| `config`     | show every setting and which layer decided it |
| `serve`      | run headless, with no terminal UI             |

## Settings

Config file, then environment, then command line. Later has higher priority.

| Setting             | Command line               | Environment        | Default             |
| ------------------- | -------------------------- | ------------------ | ------------------- |
| config file         | `--config`                 | `SHELFMPV_CONFIG`   | platform config dir |
| player              | `--mpv`                    | `SHELFMPV_MPV`      | `mpv` from path     |
| extra mpv arguments | `--mpv-arg` (repeat)       | `SHELFMPV_MPV_ARGS` | none                |
| artwork             | `--posters`/`--no-posters` | `SHELFMPV_POSTERS`  | on                  |
| offer to skip intros | `--skip-intro`/`--no-skip-intro` | `SHELFMPV_SKIP_INTRO` | on          |
| skip intros unasked | `--skip-intro-always`/`--no-skip-intro-always` | `SHELFMPV_SKIP_INTRO_ALWAYS` | off |
| offer to skip credits | `--skip-credits`/`--no-skip-credits` | `SHELFMPV_SKIP_CREDITS` | on |
| hide a home shelf   | `--hide-shelf` (repeat)    | `SHELFMPV_HIDE_SHELVES` | on deck         |
| picture quality     | `--quality`                | `SHELFMPV_QUALITY`  | `original`          |
| the mouse           | `--mouse`/`--no-mouse`     | `SHELFMPV_MOUSE`    | on                  |
| name on the splash  | `--splash`/`--no-splash`   | `SHELFMPV_SPLASH`   | on                  |
| log filter          | `--log`                    | `SHELFMPV_LOG`      | `warn`              |
| where logs go       | `--log-file`               | `SHELFMPV_LOG_FILE` | file in state dir   |

Extra arguments after shelfmpv's are handed to mpv directly:

```
shelfmpv --mpv-arg --vo=gpu-next --mpv-arg --profile=fast
```

`SHELFMPV_MPV_ARGS` splits on whitespace; an argument containing a space needs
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

### Home screen

On Plex, what home holds is the server's to decide: shelfmpv asks it which shelves belong
there and shows them in the order it gives, so home looks like it does in any other Plex
client. Jellyfin leaves home to its apps, so shelfmpv lays it out the way they do: Continue
Watching, Next Up, then what is new in each library, leaving out any library your Jellyfin
settings keep out of Latest. The library list goes underneath either way.

`hide_shelves` allows customisation. On Plex, name a shelf the way the server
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

`SHELFMPV_HIDE_SHELVES` takes a comma separated list; `--hide-shelf` takes one at a time and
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
else is a ceiling:

```
original   20 Mbps   12 Mbps   8 Mbps   4 Mbps   3 Mbps   2 Mbps   1.5 Mbps   720 kbps
```

`Q` opens the ladder from anywhere and marks what is in force. Changing quality mid-playback
restarts the player from the same point.

Music ignores this setting.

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

hide_shelves       home.ondeck                                   default
log                warn                                          default
log_file           /home/you/.local/state/shelfmpv/shelfmpv.log  default
mpv                mpv                                           default
posters            on                                            default
cast.enabled       on                                            default
cast.name          your-machine                                  default
cast.port          32500                                         default
```


Everything is listed, except tokens.

### Skipping intros and credits

Where the server has found an intro or credits, mpv shows `Seek forward to skip intro`
while it plays; seeking forward during it jumps to the end instead of seeking. No key is
taken over, so whatever you have bound to seek still does exactly what it did. Each marker
is stepped over once, so seeking back into one to watch it works.

`skip_intro_always` skips intros with no keypress. There is deliberately no equivalent for
credits.

## Casting

shelfmpv is castable unless told otherwise.

On Jellyfin it offers itself through the server it is signed in to, and shows in the cast
menu of Jellyfin apps signed in as you for as long as it runs. Only the first two settings
below apply there, and no port has to be open. The rest of this section is Plex's: there
shelfmpv runs a cast target of its own, which controllers connect to directly.

| Setting      | Command line        | Environment              | Default                       |
| ------------ | ------------------- | ------------------------ | ----------------------------- |
| on or off    | `--no-cast`         | `SHELFMPV_CAST`           | on                            |
| name         | `--cast-name`       | `SHELFMPV_CAST_NAME`      | this machine's hostname       |
| bind address | `--cast-bind`       | `SHELFMPV_CAST_BIND`      | `0.0.0.0`                     |
| port         | `--cast-port`       | `SHELFMPV_CAST_PORT`      | `32500`                       |
| interface    | `--cast-interface`  | `SHELFMPV_CAST_INTERFACE` | whichever the routing table picks |

`--cast-port 0` takes any free port and announces it. `--cast-interface` picks the address to be discovered on.

### Ports needed for Plex casting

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

The flake exports a module that runs the cast target as a service.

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
| `openFirewall` | `false` | open TCP `cast.port` and UDP 32412, which only Plex casting uses (see [Ports](#ports)) |
| `logFilter` | `null` | for example `"shelfmpv=debug"` |
| `extraArgs` | `[ ]` | appended to the command line verbatim |
| `cast.name` | hostname | the name shown in cast menus |
| `cast.port` | `32500` | the port controllers send commands to |
| `cast.bind` | `"0.0.0.0"` | the address to accept commands on |
| `cast.interface` | `null` | the interface to be discovered on |

## Hacking

[ARCHITECTURE.md](ARCHITECTURE.md) covers the module layout and code structure.

```
just test        # the rust suite
nix flake check  # that, plus three vm tests that cast a real video into a real mpv
```

## License

[LICENSE](LICENSE)
