# One suite, run once per backend.
#
# A VM test of this program is mostly a test of the program: that the unit comes up, that
# a controller is answered, that mpv is handed what it was configured with, that a queue
# reaches the player in the right order. None of that changes with the server behind it,
# so none of it should be written twice - the second copy is where the two quietly stop
# agreeing.
#
# What does change is how a server is brought up, how a library is made out of the media
# on disk, and how it is asked what it thinks happened. That is all a backend supplies:
#
#   name    what the check is called
#   node    the NixOS configuration the server needs
#   script  a `Server` class, instantiated against the machine as `server`
#
# and the suite asks it questions rather than knowing any of the answers itself. A
# backend that cannot actually contradict a wrong request says `real = False` and the
# subtests that ask a server to arbitrate are skipped for it.
{
  self,
  pkgs,
  backend,
}:
let
  media = import ./lib/media.nix { inherit pkgs; };
  server = import backend { inherit pkgs media; };

  facts = pkgs.writeText "shelfmpv-test-facts.json" (builtins.toJSON media.facts);
  paths = pkgs.writeText "shelfmpv-test-paths.json" (builtins.toJSON media.paths);
in
pkgs.testers.runNixOSTest {
  name = "shelfmpv-${server.name}";

  nodes.player = {
    imports = [
      (import ./lib/player.nix { inherit self; })
      server.node
    ];
  };

  testScript =
    # python
    ''
      import json

      # What the library is known to hold, rather than the same numbers spelled into both
      # the derivation that builds it and the assertions that count it. Read out of the
      # store rather than spelled into the script, because json quoted into a nix string
      # quoted into python has two chances to be wrong and no way to say so.
      FIXTURE = json.loads(open("${facts}").read())
      PATHS = json.loads(open("${paths}").read())

    ''
    + builtins.readFile ./lib/driver.py
    + "\n"
    + builtins.readFile ./lib/backend.py
    + "\n"
    + server.script
    + ''

      server = Server(player)

    ''
    + builtins.readFile ./lib/suite.py;
}
