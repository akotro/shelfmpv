{ pkgs, media }:
{
  name = "jellyfin";

  node = {
    virtualisation.memorySize = 4096;
    virtualisation.diskSize = 8192;

    services.jellyfin.enable = true;

    systemd.tmpfiles.rules = media.rules;
  };

  script = builtins.readFile ./jellyfin.py;
}
