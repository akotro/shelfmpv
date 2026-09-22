{ self, pkgs }:
let
  # Thirty seconds of test pattern, so playback is still running while the assertions
  # are made. mpeg4 rather than x264 to keep the decoder a built-in one.
  video =
    pkgs.runCommand "plexmpv-test-video.mp4" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; }
      ''
        ffmpeg -loglevel error -f lavfi -i testsrc=duration=30:size=320x240:rate=10 \
          -pix_fmt yuv420p -c:v mpeg4 out.mp4
        mv out.mp4 $out
      '';

  record = "/tmp/timeline.jsonl";
in
pkgs.testers.runNixOSTest {
  name = "plexmpv-cast";

  nodes.player =
    { pkgs, ... }:
    {
      imports = [ self.nixosModules.plexmpv ];

      virtualisation.memorySize = 2048;
      environment.systemPackages = [ pkgs.curl ];
      # Pinned rather than left to the default so the rules can be read back one way.
      networking.nftables.enable = true;

      users.users.alice = {
        isNormalUser = true;
        uid = 1000;
        # The service belongs to a graphical session on a real machine. There is none
        # here, so the user instance has to exist without anyone logging in.
        linger = true;
      };

      services.plexmpv = {
        enable = true;
        openFirewall = true;
        logFilter = "plexmpv=debug";
        mpvArgs = [
          "--vo=null"
          "--ao=null"
          "--no-config"
        ];
      };

      systemd.services.stub-plex = {
        description = "A Plex server just real enough to play something";
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          ExecStart = "${pkgs.python3}/bin/python3 ${./stub-plex.py} ${video} ${record} 32400";
          Restart = "always";
        };
      };
    };

  testScript =
    # python
    ''
      import json

      record = "${record}"

      player.wait_for_unit("stub-plex.service")
      player.wait_for_open_port(32400)

      # plexmpv reads the same config the terminal ui does. Signing in is interactive, so
      # the cached connection is written directly - that is all `plexmpv login` leaves
      # behind that matters here.
      config = {
          "client_id": "11111111-2222-3333-4444-555555555555",
          "token": "stub-token",
          "server_id": "stub-server",
          "server_uri": "http://127.0.0.1:32400",
          "server_token": "stub-token",
      }
      player.succeed("mkdir -p /home/alice/.config/plexmpv")
      player.succeed(
          "cat > /home/alice/.config/plexmpv/config.json << 'EOF'\n"
          + json.dumps(config, indent=2)
          + "\nEOF"
      )
      player.succeed("chown -R alice:users /home/alice/.config")

      player.wait_for_unit("user@1000.service")
      user = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user {}'"

      with subtest("the service starts and listens for controllers"):
          player.succeed(user.format("start plexmpv"))
          player.wait_for_open_port(32500)
          resources = player.succeed("curl -sf http://localhost:32500/resources")
          assert 'product="plexmpv"' in resources, resources

      with subtest("a controller can start playback"):
          player.succeed(
              "curl -sf 'http://localhost:32500/player/playback/playMedia"
              "?key=/library/metadata/1&offset=0'"
          )
          player.wait_until_succeeds("pgrep -x mpv", timeout=60)

          # The module writes mpvArgs out as --mpv-arg=--vo=null: a hyphen-leading value
          # attached with an equals sign, which is the shape most likely to be mangled
          # between the unit file, plexmpv's own parsing and mpv. Read it back off the
          # process rather than trusting that it survived the trip.
          launched = player.succeed("tr '\\0' ' ' < /proc/$(pgrep -x mpv)/cmdline")
          for argument in ["--vo=null", "--ao=null", "--no-config"]:
              assert argument in launched, f"mpv never got {argument}: {launched}"

      with subtest("progress is reported back to the server"):
          player.wait_until_succeeds(f"grep -q playing {record}", timeout=60)
          reports = [json.loads(line) for line in player.succeed(f"cat {record}").splitlines()]
          playing = [r for r in reports if r.get("state") == "playing"]
          assert playing, reports
          assert playing[0]["ratingKey"] == "1", playing[0]
          assert int(playing[0]["duration"]) == 30000, playing[0]

      with subtest("a controller can pause and resume"):
          player.succeed("curl -sf http://localhost:32500/player/playback/pause")
          player.wait_until_succeeds(f"grep -q paused {record}", timeout=60)
          player.succeed("curl -sf http://localhost:32500/player/playback/play")

      with subtest("a controller can stop, and mpv goes away"):
          player.succeed("curl -sf http://localhost:32500/player/playback/stop")
          player.wait_until_fails("pgrep -x mpv", timeout=60)

      with subtest("the firewall lets a controller in"):
          rules = player.succeed("nft list ruleset")
          assert "32500" in rules, "the cast port was not opened"
          assert "32412" in rules, "the discovery port was not opened"
    '';
}
