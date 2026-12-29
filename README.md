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

- Direct play in mpv, resuming where you left off.
- Choose which version to play when a title is on several servers, in several libraries or in
  several files.
- Progress reporting to the server.
- Audio and subtitle track syncing with the server backend.
- Skippable markers (intros/credits etc.) support, also added as mpv chapters.
- Seasons, playlists and albums are loaded into mpv's playlist with gapless playback support.
- Mark watched and unwatched from the list.
- Currently playing dashboard.
- Transcoding support with selectable quality profiles.
- Acts as a cast target with an optional headless mode.
- Switch between different servers across both Plex and Jellyfin
- One home screen for every Plex server on the account.
- Auto refresh
- Customisable home screen for libraries and shelves.
- Mouse support.

## Requirements

[mpv](https://mpv.io/installation/). The install scripts offer to install it, and the Nix package's
bundled mpv is used only when there is no `mpv` on `PATH` and no `--mpv` given.
Either way mpv reads your own `mpv.conf`.

To be cast to from Plex, shelfmpv needs inbound UDP `32412` and TCP `32500`.
See [Casting](#casting).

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
`SHELFMPV_INSTALL_DIR` changes where the Linux binary is installed, `~/.local/bin` by default.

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
shelfmpv use-server <name>   # or --all, to browse every Plex server at once
shelfmpv                     # open the TUI
```

Jellyfin:

```
shelfmpv login jellyfin https://jellyfin.example.org    # sign in with a quick connect code or username and password/api key
shelfmpv
```

Use the final Jellyfin URL, including any proxy path. Login does not follow redirects.
A changed address requires a fresh sign-in, even if the server ID matches. LAN
discovery supports QuickConnect; passwords and API keys require an explicit URL.

`shelfmpv servers` lists signed in servers, and `shelfmpv use-server` switches between them.

With two or more Plex servers, `shelfmpv use-server --all`, or "All Plex servers" under `tab`,
puts all of them on one home screen. It opens as soon as one answers and the others join as they
do. The status line names any that could not be reached, and `r` on home tries those again. The full
errors are in the log (`L`).
`f` searches all that are connected and names any that fails or takes longer than 5 seconds.
"All Movies", "All TV Shows" and "All Music" list the libraries of all of them as one, except home
videos, and the "Recently Added" headings open everything behind those shelves, newest first.
"Popular in Your Libraries" is one shelf too: the first title of each server, then the second of
each, and so on. Its heading opens the whole list in the same order.
`s`, `F` and `i` sort and narrow those "All" lists too, by title, date added or release date, to
what is unwatched, and to a letter.
Lists that mix servers name the server or servers of each item, and so does the detail pane.
A Plex controller can play from any of them. `serve` and the other commands, `search` included,
keep to one server: the one chosen before. If there was none, one is picked, preferably one you own.

On Plex, `p` on a library in the "Libraries" part of home takes it off home: its own shelves go, and
its titles leave "Continue Watching", "Popular", "Recently Added" and "All Movies" and the like.
"More libraries" below the others lists the ones that are off, and `p` there puts one back, after
the rest. `J` and `K` move a library down and up among those on home, of whichever server, and the
shelves that the libraries of one server give follow that order. Search still covers every library,
and a heading of one server's own shelf still opens all of it. A library that is added to a server
after the first of these changes starts under "More libraries". A server that could not be reached
until then keeps all of its libraries on home. On Jellyfin this is chosen on the server.

With several Plex servers, `m` on home switches to a layout by library, much like Plex Web's. In
place of one "Recently Added" of all servers, each library on home has its own shelves, in the order
of the libraries. "Continue Watching" and "Popular in Your Libraries" stay one shelf each, and
shelves of a whole server, such as "On Deck", are left out. `m` again goes back, and the choice is
remembered.

Tokens, the server in use, the libraries and layout of home and the last known address are stored in
`state.json`, in `~/.local/state/shelfmpv` on Linux and in your platform's local data directory elsewhere.
shelfmpv manages that file itself. It does not write `config.json`, except for the one-time
move below, so the config file can be tracked in a dotfiles repo.

### Upgrading from v0.3.0

v0.3.0 kept sign-ins in `config.json`. They move to `state.json` by themselves the first time
a newer version needs them, and the options stay where they are.

- v0.3.0 cannot read the config file afterwards.
- Restart `shelfmpv serve` if it is running.
- If `config.json` was ever committed to git, revoke the tokens in it, because the history
  still has them.
- `--config` no longer selects an account. Use `SHELFMPV_STATE` for that.
- If shelfmpv warns about old sign-ins in the config file, remove the keys it names by hand.

## Keys

| Key               | Does                            |
| ----------------- | ------------------------------- |
| `j` / `k`         | move down / up                  |
| `ctrl-d`/`ctrl-u` | move by ten                     |
| `g` / `G`         | first / last row                |
| `enter`, `l`      | play, or open a show or shelf. With several versions, choose one first |
| `esc`, `h`        | clear filter, then go back      |
| `/`               | filter rows on screen           |
| `f`               | search the whole library        |
| `s`               | order the library by            |
| `F`               | narrow the library to           |
| `i`               | jump to a letter                |
| `w` / `u`         | mark watched / unwatched        |
| `p`               | take a Plex library off home, or put it back |
| `J` / `K`         | move a Plex library down / up on home |
| `m`               | show home by library, or all Plex servers merged |
| `r`               | refresh this screen, and on home retry unreachable servers |
| `tab`             | switch server, or use all Plex servers |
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
| `use-server` | choose a server, by name or identifier, or `--all` Plex servers |
| `sections`   | list library sections                         |
| `browse`     | list items in a section                       |
| `item`       | show one item, including media parts          |
| `children`   | seasons of a show, episodes of a season       |
| `continue`   | Continue Watching                             |
| `search`     | search the library                            |
| `raw`        | GET any server path and pretty-print the JSON |
| `config`     | show every setting and which layer decided it |
| `serve`      | run headless, with no terminal UI             |

## Configuration

Option precedence is taken from the config file, then environment vars, then command line.

| Setting             | Command line               | Environment        | Default             |
| ------------------- | -------------------------- | ------------------ | ------------------- |
| config file         | `--config`                 | `SHELFMPV_CONFIG`   | platform config dir |
| state file (sign-ins) | none                     | `SHELFMPV_STATE`    | platform state dir  |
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

`shelfmpv config` shows configured settings:

```
config file  /home/$USER/.config/shelfmpv/config.json
state file   /home/$USER/.local/state/shelfmpv/state.json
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

## Casting

shelfmpv is castable unless told otherwise.

On Jellyfin it offers itself through the server it is signed in to, and shows in the cast
menu of Jellyfin apps signed in as you for as long as it runs. Only the first two settings
below apply there, and no port has to be open. The rest of this section is Plex's: there
shelfmpv runs a cast target of its own, which controllers connect to directly.

**Plex controllers are not authenticated.** Any reachable device with a private,
link-local or loopback address can read the timeline and control playback. This
includes other devices on shared Wi-Fi. Only allow trusted peers through your
firewall. On untrusted networks, use `--no-cast` or `--cast-bind 127.0.0.1` for
local control without LAN discovery.

For Plex Web, use `https://app.plex.tv` or the exact origin (scheme, host and port)
of the Plex server shelfmpv is using. A different proxy address or port does not
match. With all Plex servers in use, it has to be the one you had chosen before that,
even while something plays from another. If you are not sure which that is, use
`https://app.plex.tv`. Native remotes do not need a browser origin.

| Setting      | Command line        | Environment              | Default                       |
| ------------ | ------------------- | ------------------------ | ----------------------------- |
| on or off    | `--no-cast`         | `SHELFMPV_CAST`           | on                            |
| name         | `--cast-name`       | `SHELFMPV_CAST_NAME`      | this machine's hostname       |
| bind address | `--cast-bind`       | `SHELFMPV_CAST_BIND`      | `0.0.0.0`                     |
| port         | `--cast-port`       | `SHELFMPV_CAST_PORT`      | `32500`                       |
| interface    | `--cast-interface`  | `SHELFMPV_CAST_INTERFACE` | whichever the routing table picks |

`--cast-port 0` takes any free port and announces it. `--cast-interface` picks the address to be discovered on.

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

### Ports needed for Plex casting

| port | direction | what for |
| --- | --- | --- |
| TCP 32500 | inbound | the control server controllers connect to (`--cast-port`) |
| UDP 32412 | inbound | discovery searches from servers and controllers |
| UDP 32413 | outbound | announcing ourselves - needs no inbound rule |

For LAN discovery and playback, allow both inbound ports from trusted networks only.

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

It is a **user** service, bound to `graphical-session.target`. It shares the
terminal UI's settings in `~/.config/shelfmpv/config.json` and its sign-ins in
`~/.local/state/shelfmpv/state.json`, so sign in once with
`shelfmpv login plex` or `shelfmpv login jellyfin` before starting it - until then the service fails and retries.

| Option | Default | What it does |
| --- | --- | --- |
| `enable` | `false` | |
| `package` | this flake's | the shelfmpv to run |
| `mpv` | `pkgs.mpv` | the player package - a user service has no login shell's `PATH` |
| `mpvArgs` | `[ ]` | extra arguments to hand mpv |
| `openFirewall` | `false` | open TCP `cast.port` and UDP 32412 on all interfaces; leave off for custom [firewall rules](#ports-needed-for-plex-casting) |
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

## Acknowledgements

shelfmpv was inspired by [plex-mpv-shim](https://github.com/iwalton3/plex-mpv-shim) and [jellyfin-mpv-shim](https://github.com/jellyfin/jellyfin-mpv-shim).

## License

[LICENSE](LICENSE)
