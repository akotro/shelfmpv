{
  description = "shelfmpv - a TUI for browsing Plex/Jellyfin and playing in mpv";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      ...
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ (import rust-overlay) ];
            }
          )
        );
      toolchainOf = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          toolchain = toolchainOf pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
        in
        rec {
          default = shelfmpv;
          shelfmpv = rustPlatform.buildRustPackage {
            pname = "shelfmpv";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            # The end-to-end tests drive the binary through a pty and want a writable
            # home for the config they are given.
            preCheck = "export HOME=$TMPDIR";
            useNextest = true;

            # mpv comes along so `nix run` plays without anything installed, but last on
            # the path: an mpv the user already has is still the one found first.
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postInstall = ''
              wrapProgram $out/bin/shelfmpv --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.mpv ]}
            '';

            meta = {
              description = "A TUI for browsing Plex/Jellyfin and playing in mpv";
              mainProgram = "shelfmpv";
              license = pkgs.lib.licenses.mit;
              platforms = pkgs.lib.platforms.unix;
            };
          };
        }
      );

      nixosModules = rec {
        default = shelfmpv;
        shelfmpv = import ./nix/module.nix { inherit self; };
      };

      # Both vm tests need a builder offering the `kvm` and `nixos-test` system
      # features, which is what running them under ci comes down to.
      checks = forAllSystems (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.shelfmpv;

        # One suite, run once per backend. The subtests about shelfmpv itself hold
        # everywhere; the ones that ask a server to arbitrate are skipped where the
        # server is a stub and would only ever agree.

        # Against a stub: no unfree package, no scanner, no waiting. Worth running on
        # every change, and worth nothing as evidence about any real server.
        player = import ./nix/suite.nix {
          inherit self pkgs;
          backend = ./nix/backends/fake.nix;
        };

        # Against Plex Media Server itself, which only shows its side effects but does
        # reject anything malformed. It is unfree, so it gets its own nixpkgs rather than
        # letting the package and devshell inherit that.
        plex = import ./nix/suite.nix {
          inherit self;
          pkgs = import nixpkgs {
            inherit (pkgs.stdenv.hostPlatform) system;
            config.allowUnfree = true;
          };
          backend = ./nix/backends/plex.nix;
        };

        # Against Jellyfin itself, set up from nothing through its first-run wizard. The
        # one check that drives shelfmpv the way a Jellyfin controller does: through the
        # server rather than to the player.
        jellyfin = import ./nix/suite.nix {
          inherit self pkgs;
          backend = ./nix/backends/jellyfin.nix;
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.just
            pkgs.nix-fast-build
            pkgs.nix-output-monitor

            (toolchainOf pkgs)
            pkgs.cargo-nextest
            pkgs.cargo-watch
            pkgs.pkg-config

            (pkgs.python3.withPackages (_: pkgs.nixos-test-driver.propagatedBuildInputs))
            pkgs.basedpyright
            pkgs.ruff
          ];

          # The vm test scripts drive machines the NixOS test driver defines, and
          # `nix/__builtins__.pyi` names them from its `test_driver` package.
          # basedpyright asks `python` where packages are, so this is how the scripts
          # are checked against the real driver rather than a copy. The driver is an
          # application, not a library, so a python env will take its dependencies but
          # not the driver itself.
          PYTHONPATH = "${pkgs.nixos-test-driver}/${pkgs.python3.sitePackages}";
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
