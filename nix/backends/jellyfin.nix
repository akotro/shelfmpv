# Jellyfin itself. Free, so unlike Plex it needs nothing allowed, and set up from nothing
# through its first-run wizard, since there is no account service for it to ask.
{ pkgs, media }:
{
  name = "jellyfin";

  node = {
    # A real server indexing a real library, which neither fits nor finishes in the
    # defaults.
    virtualisation.memorySize = 4096;
    virtualisation.diskSize = 8192;

    services.jellyfin.enable = true;

    # Only a backend with a scanner has any use for a library on disk, so the media is
    # planted here rather than alongside the player.
    systemd.tmpfiles.rules = media.rules;
  };

  script = builtins.readFile ./jellyfin.py;
}
