{ pkgs, media }:
{
  name = "plex";

  node = {
    virtualisation.memorySize = 4096;
    virtualisation.diskSize = 8192;

    # Unclaimed on purpose: the sandbox has no route to plex.tv, and an unclaimed
    # server answers local requests without an account.
    services.plex.enable = true;

    systemd.tmpfiles.rules = media.rules;
  };

  script = builtins.readFile ./plex.py;
}
