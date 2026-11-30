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
        "aarch64-darwin"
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
      buildToolchainOf =
        pkgs:
        let
          t = (builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain;
        in
        pkgs.rust-bin.${t.channel}.latest.minimal.override { inherit (t) targets; };
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          toolchain = buildToolchainOf pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
          windows = pkgs.pkgsCross.mingw-msvcrt-x86_64;
        in
        rec {
          default = shelfmpv;
          shelfmpv = rustPlatform.buildRustPackage {
            pname = "shelfmpv";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            preCheck = "export HOME=$TMPDIR";
            useNextest = true;

            # mpv so `nix run` plays with nothing installed, suffix rather than prefix
            # so an mpv the user already has is still the one found first.
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postInstall = ''
              wrapProgram $out/bin/shelfmpv --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.mpv ]}
            '';

            meta = {
              description = "A TUI for browsing Plex/Jellyfin and playing in mpv";
              mainProgram = "shelfmpv";
              license = pkgs.lib.licenses.gpl3Plus;
              platforms = pkgs.lib.platforms.unix;
            };
          };

          shelfmpv-windows =
            (windows.makeRustPlatform {
              cargo = toolchain;
              rustc = toolchain;
            }).buildRustPackage
              {
                pname = "shelfmpv";
                version = "0.1.0";
                src = ./.;
                cargoLock.lockFile = ./Cargo.lock;
                buildInputs = [ windows.windows.pthreads ];
                doCheck = false;
                meta.mainProgram = "shelfmpv";
              };
        }
      );

      nixosModules = rec {
        default = shelfmpv;
        shelfmpv = import ./nix/module.nix { inherit self; };
      };

      checks = forAllSystems (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.shelfmpv;

        windows-cross = self.packages.${pkgs.stdenv.hostPlatform.system}.shelfmpv-windows;

        player = import ./nix/suite.nix {
          inherit self pkgs;
          backend = ./nix/backends/fake.nix;
        };

        plex = import ./nix/suite.nix {
          inherit self;
          pkgs = import nixpkgs {
            inherit (pkgs.stdenv.hostPlatform) system;
            config.allowUnfree = true;
          };
          backend = ./nix/backends/plex.nix;
        };

        jellyfin = import ./nix/suite.nix {
          inherit self pkgs;
          backend = ./nix/backends/jellyfin.nix;
        };
      });

      devShells = forAllSystems (
        pkgs:
        let
          windows = pkgs.pkgsCross.mingw-msvcrt-x86_64;
        in
        {
          default = pkgs.mkShell {
            packages = [
              windows.stdenv.cc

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

            # The scripts are checked against the real NixOS test driver: it is an
            # application, not a library, so the env above carries only its dependencies
            # and this is where `nix/__builtins__.pyi` finds its `test_driver` package.
            PYTHONPATH = "${pkgs.nixos-test-driver}/${pkgs.python3.sitePackages}";

            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER = "x86_64-w64-mingw32-gcc";
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-L native=${windows.windows.pthreads}/lib";
          };
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
