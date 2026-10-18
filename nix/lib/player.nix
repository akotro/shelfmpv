{ self }:
{ pkgs, ... }:
{
  imports = [ self.nixosModules.shelfmpv ];

  environment.systemPackages = [
    pkgs.curl
    pkgs.socat
  ];
  # Pinned, so the rules can be read back with `nft`.
  networking.nftables.enable = true;

  users.users.alice = {
    isNormalUser = true;
    uid = 1000;
    # No one logs in here, so the user instance has to exist without a login.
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
