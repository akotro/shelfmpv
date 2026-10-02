# The machine under test, with no opinion about which server it will be pointed at.
#
# Everything here is about shelfmpv itself - the unit, the user it belongs to, the firewall
# it asks to be let through - so it is identical whichever backend the suite is running
# against, and stays identical when a second one arrives.
{ self }:
{ pkgs, ... }:
{
  imports = [ self.nixosModules.shelfmpv ];

  environment.systemPackages = [
    pkgs.curl
    # mpv's own playlist is read over its ipc socket, which is the only way to see what
    # the player was actually handed rather than what the server was asked for.
    pkgs.socat
  ];
  # Pinned rather than left to the default so the rules can be read back one way.
  networking.nftables.enable = true;

  users.users.alice = {
    isNormalUser = true;
    uid = 1000;
    # The service belongs to a graphical session on a real machine. There is none here,
    # so the user instance has to exist without anyone logging in.
    linger = true;
  };

  services.shelfmpv = {
    enable = true;
    openFirewall = true;
    logFilter = "shelfmpv=debug";
    mpvArgs = [
      "--vo=null"
      "--ao=null"
      "--no-config"
    ];
  };
}
