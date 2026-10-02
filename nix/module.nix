{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.shelfmpv;

  # Fixed in the protocol rather than by us: this is where a player is searched for,
  # so it cannot be moved without becoming undiscoverable.
  discoveryPort = 32412;

  # An option left unset is a null, and dropping those is the whole reason to describe
  # the command line as an attribute set: a list becomes the flag repeated, which is
  # what --mpv-arg wants, and everything is quoted for us.
  flags = lib.cli.toCommandLineShellGNU { } {
    cast-name = cfg.cast.name;
    cast-bind = cfg.cast.bind;
    cast-port = cfg.cast.port;
    cast-interface = cfg.cast.interface;
    mpv = lib.mapNullable lib.getExe cfg.mpv;
    mpv-arg = cfg.mpvArgs;
    hide-shelf = cfg.hideShelves;
    log = cfg.logFilter;
  };

  command = lib.concatStringsSep " " (
    [
      (lib.getExe cfg.package)
      "serve"
      flags
    ]
    ++ map lib.escapeShellArg cfg.extraArgs
  );
in
{
  options.services.shelfmpv = {
    enable = lib.mkEnableOption ''
      shelfmpv as a Plex cast target.

      This is a user service, not a system one: playing something opens an mpv window,
      so it has to belong to the graphical session that owns a screen to draw on. It
      reads the same `~/.config/shelfmpv/config.json` the terminal UI does, so sign in
      once with `shelfmpv login` before starting it - until then the service fails and
      retries, because there is no server to talk to
    '';

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.shelfmpv;
      defaultText = lib.literalExpression "shelfmpv from this flake";
      description = "The shelfmpv package to run.";
    };

    mpv = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = pkgs.mpv;
      defaultText = lib.literalExpression "pkgs.mpv";
      description = ''
        The player to hand files to. A user service does not inherit a login shell's
        `PATH`, so naming the package outright is what makes it findable. `null` leaves
        shelfmpv to look for `mpv` on whatever `PATH` the service has.

        This picks the binary only; mpv still reads the user's own `mpv.conf`.
      '';
    };

    mpvArgs = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "--fullscreen" ];
      description = "Extra arguments to hand mpv, one per element.";
    };

    hideShelves = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "home.ondeck" ];
      description = ''
        Shelves to leave off the home screen, named as the server names them.

        What belongs on home is otherwise the server's to decide. Prefer a shelf's
        `context` without its `hub.` prefix - `movie.recentlyadded` - over its
        `hubIdentifier`, which carries a library number that changes when libraries do.
        `shelfmpv raw /hubs/promoted` lists what a server offers.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Open the ports shelfmpv has to be reached on: TCP `cast.port` and UDP 32412.

        Worth turning on, because the failure when they are shut reads like anything but
        a firewall: announcing itself only goes outward, so shelfmpv still registers and
        still appears in cast menus, and playing something then fails with a long pause
        and a generic error. A firewall that drops rather than rejects makes an open
        port and a closed one look identical until the timeout.
      '';
    };

    logFilter = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "shelfmpv=debug";
      description = "Log filter, in the usual `tracing` form. `null` keeps the default.";
    };

    extraArgs = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Further arguments appended to the command line verbatim.";
    };

    cast = {
      name = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        defaultText = lib.literalExpression "null, meaning this machine's hostname";
        description = "The name shown in cast menus.";
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 32500;
        description = "The port controllers send commands to.";
      };

      bind = lib.mkOption {
        type = lib.types.str;
        default = "0.0.0.0";
        description = "The address to accept cast commands on.";
      };

      interface = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "192.168.1.10";
        description = ''
          The address of the interface to be discovered on, for a machine on more than
          one network. `null` leaves the choice to the routing table.
        '';
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.openFirewall -> cfg.cast.port != 0;
        message = ''
          services.shelfmpv.openFirewall cannot open port 0: it means "any free port",
          which is not known until shelfmpv has started. Pick a fixed cast.port, or turn
          openFirewall off and open the port yourself.
        '';
      }
    ];

    networking.firewall = lib.mkIf cfg.openFirewall {
      allowedTCPPorts = [ cfg.cast.port ];
      allowedUDPPorts = [ discoveryPort ];
    };

    systemd.user.services.shelfmpv = {
      description = "shelfmpv, a Plex cast target playing in mpv";
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];

      serviceConfig = {
        ExecStart = command;
        Restart = "on-failure";
        # Long enough that an unsigned-in config does not spin, short enough that a
        # server coming up after us is picked up without waiting around.
        RestartSec = 10;
      };
    };
  };
}
