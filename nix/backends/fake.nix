# A server just real enough for the player to be exercised against.
#
# It agrees with whatever it is sent, so it can prove nothing about a request being right
# - that is what the real backends are for, and why this one declares itself unreal and
# skips every subtest that asks a server what it thinks happened.
#
# What it is still worth having: it needs no unfree package, no scanner and no minutes of
# waiting, so the checks about shelfmpv itself - that the unit comes up, that the firewall
# opens, that mpv is handed the arguments it was configured with - can be run in the time
# it takes to boot a VM.
{ pkgs, media }:
let
  # Thirty seconds of test pattern, so playback is still running while the assertions are
  # made. Its own rather than the shared library's, because nothing here scans: a stub
  # with one hardcoded item has no use for eight episodes it would never mention.
  video =
    pkgs.runCommand "shelfmpv-stub-video.mp4" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; }
      ''
        ffmpeg -loglevel error -f lavfi -i testsrc=duration=30:size=320x240:rate=10 \
          -pix_fmt yuv420p -c:v mpeg4 out.mp4
        mv out.mp4 $out
      '';

  record = "/tmp/timeline.jsonl";
in
{
  name = "player";

  node = {
    virtualisation.memorySize = 2048;

    systemd.services.stub-plex = {
      description = "A Plex server just real enough to play something";
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        ExecStart = "${pkgs.python3}/bin/python3 ${../stub-plex.py} ${video} ${record} 32400";
        Restart = "always";
      };
    };
  };

  script = ''
    RECORD = "${record}"

  ''
  + builtins.readFile ./fake.py;
}
