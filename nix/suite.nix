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
