# Plex Media Server itself. Unfree, slow to scan, and the only thing that can tell us we
# got a request wrong.
{ pkgs, media }:
{
  name = "plex";

  node = {
    # A real server indexing a real library, which neither fits nor finishes in the
    # defaults.
    virtualisation.memorySize = 4096;
    virtualisation.diskSize = 8192;

    # Unclaimed, because the sandbox has no way to reach plex.tv. That is what makes this
    # work: an unclaimed server answers local requests without an account.
    services.plex.enable = true;

    # Only a backend with a scanner has any use for a library on disk, so the media is
    # planted here rather than alongside the player.
    systemd.tmpfiles.rules = media.rules;
  };

  script = builtins.readFile ./plex.py;
}
