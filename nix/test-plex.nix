{ self, pkgs }:
let
  # Named so the scanner can make something of it: with no network the agents cannot
  # match anything, but Plex still reads a title and year off the filename.
  #
  # Ten minutes, and small and slow so it stays quick to make. The length matters: Plex
  # will not keep progress through a video only seconds long, so a short one makes the
  # whole thing look broken when it is only being sensible.
  video = pkgs.runCommand "Test Movie (2026).mp4" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
    ffmpeg -loglevel error -f lavfi -i testsrc=duration=600:size=160x120:rate=5 \
      -pix_fmt yuv420p -c:v mpeg4 out.mp4
    mv out.mp4 $out
  '';
in
pkgs.testers.runNixOSTest {
  name = "plexmpv-against-plex";

  nodes.player =
    { pkgs, ... }:
    {
      imports = [ self.nixosModules.plexmpv ];

      virtualisation.memorySize = 4096;
      virtualisation.diskSize = 8192;
      environment.systemPackages = [ pkgs.curl ];
      networking.nftables.enable = true;

      # Unclaimed, because the sandbox has no way to reach plex.tv. That is what makes
      # this work: an unclaimed server answers local requests without an account.
      services.plex.enable = true;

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

      users.users.alice = {
        isNormalUser = true;
        uid = 1000;
        linger = true;
      };

      systemd.tmpfiles.rules = [
        "d /media 0755 root root -"
        "C+ '/media/Test Movie (2026).mp4' 0644 root root - ${video}"
      ];
    };

  testScript =
    # python
    ''
      import json

      START = 180_000

      player.wait_for_unit("plex.service")
      player.wait_for_open_port(32400, timeout=180)

      plex = "http://127.0.0.1:32400"
      headers = "-H 'X-Plex-Client-Identifier: test' -H 'X-Plex-Product: test'"
      create = (
          f"curl -s {headers} -X POST '{plex}/library/sections"
          "?name=Films&type=movie&agent=tv.plex.agents.movie&scanner=Plex%20Movie"
          "&language=en-US&location=%2Fmedia'"
      )

      with subtest("a library can be made once plex has settled"):
          # A fresh server refuses writes while it comes up, and in more than one way:
          # 503 "running database migrations", then 400 "still starting up". Retry until
          # the section exists rather than matching on the excuse.
          for attempt in range(60):
              answer = player.succeed(create)
              if "<Directory" in player.succeed(f"curl -s {plex}/library/sections"):
                  break
              player.sleep(5)
          else:
              raise Exception(f"plex never accepted a library; last answer: {answer[:300]}")

          player.wait_until_succeeds(
              f"curl -s -H 'Accept: application/json' '{plex}/library/sections/1/all'"
              " | grep -q ratingKey",
              timeout=300,
          )

      items = json.loads(
          player.succeed(
              f"curl -s -H 'Accept: application/json' '{plex}/library/sections/1/all'"
          )
      )
      key = items["MediaContainer"]["Metadata"][0]["ratingKey"]

      # Signing in is interactive and needs plex.tv, neither of which exist here. An
      # unclaimed server does not check the token, so a cached connection is enough.
      config = {
          "client_id": "11111111-2222-3333-4444-555555555555",
          "token": "unclaimed",
          "server_id": "local",
          "server_uri": plex,
          "server_token": "unclaimed",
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

      with subtest("plexmpv reaches a real server"):
          player.succeed(user.format("start plexmpv"))
          player.wait_for_open_port(32500)

      with subtest("a controller can play a real file from a real library"):
          # Start three minutes in, comfortably past where Plex begins to care.
          player.succeed(
              "curl -sf 'http://localhost:32500/player/playback/playMedia"
              f"?key=/library/metadata/{key}&offset={START}'"
          )
          player.wait_until_succeeds("pgrep -x mpv", timeout=60)

      with subtest("plex itself records the progress plexmpv reports"):
          # The point of testing against the real thing: a stub accepts any timeline, and
          # a real server does not. If the request were malformed this would stay absent.
          def offset():
              item = json.loads(
                  player.succeed(
                      f"curl -s -H 'Accept: application/json' '{plex}/library/metadata/{key}'"
                  )
              )
              return item["MediaContainer"]["Metadata"][0].get("viewOffset")

          player.succeed("curl -sf http://localhost:32500/player/playback/pause")
          for _ in range(30):
              if offset():
                  break
              player.sleep(5)
          recorded = offset()
          assert recorded is not None, "plex recorded no progress at all"
          assert recorded >= START, f"plex recorded {recorded}, expected at least {START}"

      with subtest("stopping puts mpv away"):
          player.succeed("curl -sf http://localhost:32500/player/playback/stop")
          player.wait_until_fails("pgrep -x mpv", timeout=60)
    '';
}
