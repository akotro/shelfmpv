{
  description = "plexmpv - a Rust TUI for browsing Plex and playing in mpv";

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
          default = plexmpv;
          plexmpv = rustPlatform.buildRustPackage {
            pname = "plexmpv";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            # The end-to-end tests drive the binary through a pty and want a writable
            # home for the config they are given.
            preCheck = "export HOME=$TMPDIR";
            useNextest = true;

            meta = {
              description = "A TUI for browsing Plex and playing in mpv";
              mainProgram = "plexmpv";
              license = pkgs.lib.licenses.mit;
              platforms = pkgs.lib.platforms.unix;
            };
          };
        }
      );

      nixosModules = rec {
        default = plexmpv;
        plexmpv = import ./nix/module.nix { inherit self; };
      };

      # Both vm tests need a builder offering the `kvm` and `nixos-test` system
      # features, which is what running them under ci comes down to.
      checks = forAllSystems (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.plexmpv;

        # A stub server that records what it is sent, so the exact contents of a
        # timeline report can be asserted.
        cast = import ./nix/test.nix { inherit self pkgs; };

        # The same session against Plex Media Server itself, which only shows its
        # side effects but does reject anything malformed. It is unfree, so it gets its
        # own nixpkgs rather than letting the package and devshell inherit that.
        plex = import ./nix/test-plex.nix {
          inherit self;
          pkgs = import nixpkgs {
            inherit (pkgs.stdenv.hostPlatform) system;
            config.allowUnfree = true;
          };
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.just
            pkgs.nix-fast-build

            (toolchainOf pkgs)
            pkgs.cargo-nextest
            pkgs.cargo-watch
            pkgs.pkg-config
          ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
