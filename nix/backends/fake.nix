{ pkgs, media }:
let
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
