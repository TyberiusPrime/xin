{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/release-26.11";
    utils.url = "github:numtide/flake-utils";
    naersk.url = "github:nmattia/naersk";
    naersk.inputs.nixpkgs.follows = "nixpkgs";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      utils,
      naersk,
      rust-overlay,
    }:
    utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs { inherit system overlays; };
        rust = pkgs.rust-bin.stable."1.100.1".default.override {
          targets = [ "x86_64-unknown-linux-musl" ];
          extensions = [
            "llvm-tools-preview"
            "rust-analyzer"
          ];
        };

        naersk-lib = naersk.lib."${system}".override {
          cargo = rust;
          rustc = rust;
        };

        # The graph program's interpreter (D-59, D-74): xin-py links it and bakes in its prefix.
        python314 = pkgs.python314;

        # `cargo` for the dev shell: outside any Cargo project (in examples/, a scratch
        # directory, …) it works on xin's workspace, so `cargo run -- build` builds xin and
        # runs it here. Inside a Cargo project, and with --manifest-path, it is plain cargo.
        cargo-anywhere = pkgs.writeShellScriptBin "cargo" ''
          real=${rust}/bin/cargo
          case "''${1-}" in
            "" | -* | +*) exec "$real" "$@" ;;
            testmap)
              # It has no --manifest-path. The flag is for the %c in cargo-testmap below.
              export RUSTFLAGS="''${RUSTFLAGS-} -Cllvm-args=-runtime-counter-relocation"
              if [ -n "''${XIN_REPO-}" ] && ! "$real" locate-project >/dev/null 2>&1; then
                cd "$XIN_REPO/xin"
              fi
              exec "$real" "$@"
              ;;
          esac
          if [ -n "''${XIN_REPO-}" ] && ! "$real" locate-project >/dev/null 2>&1; then
            case " $* " in
              *" --manifest-path"*) ;;
              *)
                sub=$1
                shift
                exec "$real" "$sub" --manifest-path "$XIN_REPO/xin/Cargo.toml" "$@"
                ;;
            esac
          fi
          exec "$real" "$@"
        '';

        mypython = pkgs.python3.withPackages (
          ps: with ps; [
            blake3 # tools/xin_ref.py: independent check of the golden vectors
          ]
        );

        # Which tests cover which line (tools/coverage.sh). Not in nixpkgs.
        cargo-testmap = pkgs.rustPlatform.buildRustPackage rec {
          pname = "cargo-testmap";
          version = "0.2.0";
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-4YaqriXA526ZzBOrtrspwpKPhnDmuFT2v5HY+3fF6V4=";
          };
          cargoLock.lockFile = "${src}/Cargo.lock";
          doCheck = false;
          # %c: counters live in the mapped profile, so what a killed process ran counts too
          # (the tests of `xin watch` SIGKILL it). Needs the flag cargo-anywhere sets.
          postPatch = ''
            substituteInPlace src/collect/coverage_run.rs \
              --replace-fail '{hash}.%p.profraw' '{hash}.%p%c.profraw'
          '';
        };

        hugo-pinned = pkgs.stdenvNoCC.mkDerivation rec {
          pname = "hugo";
          version = "0.172.0"; # whatever your sites currently build with
          src = pkgs.fetchurl {
            url = "https://github.com/gohugoio/hugo/releases/download/v${version}/hugo_${version}_linux-amd64.tar.gz";
            hash = "sha256-bJRYAfgFxzDDffxquYoG+YvXXxBbtfnYzorUwbfxUDQ="; # build once, then paste in the real hash from the error
          };
          sourceRoot = ".";
          installPhase = "install -Dm755 hugo $out/bin/hugo";
        };

      in
      rec {
        packages.xin =
          (naersk-lib.buildPackage {
            pname = "xin";
            name = "xin";
            version = (builtins.fromTOML (builtins.readFile ./xin/Cargo.toml)).workspace.package.version;
            root = ./xin;
            nativeBuildInputs = with pkgs; [ pkg-config ];
            buildInputs = with pkgs; [ hdf5 ];
            PYO3_PYTHON = "${python314}/bin/python3";
            release = true;
            CARGO_PROFILE_RELEASE_debug = "0";
          }).overrideAttrs
            (old: {
              nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.makeBinaryWrapper ];
              # xin starts these by name: the sandbox (bwrap) and downloads (curl, git, tar, cp,
              # chmod) get the pinned ones, first on PATH. nix, nix-store and systemd-run stay
              # the host's: they must match its Nix daemon and its systemd user manager.
              # Shell completion: the scripts `COMPLETE=<shell> xin` prints (they call
              # $out/bin/xin back for each completion), where bash-completion, zsh and fish look.
              postInstall = (if builtins.isString (old.postInstall or null) then old.postInstall else "") + ''
                mkdir -p $out/share/bash-completion/completions $out/share/zsh/site-functions $out/share/fish/vendor_completions.d
                COMPLETE=bash $out/bin/xin > $out/share/bash-completion/completions/xin
                COMPLETE=zsh $out/bin/xin > $out/share/zsh/site-functions/_xin
                COMPLETE=fish $out/bin/xin > $out/share/fish/vendor_completions.d/xin.fish
                wrapProgram $out/bin/xin --prefix PATH : ${
                  pkgs.lib.makeBinPath [
                    pkgs.bubblewrap
                    pkgs.curl
                    pkgs.git
                    pkgs.gnutar
                    pkgs.coreutils
                  ]
                }
              '';
            });

        packages.check = naersk-lib.buildPackage {
          src = ./xin;
          mode = "check";
          name = "xin";
          nativeBuildInputs = with pkgs; [ pkg-config ];
          buildInputs = with pkgs; [ hdf5 ];
          PYO3_PYTHON = "${python314}/bin/python3";
        };

        packages.test = naersk-lib.buildPackage {
          pname = "xin";
          root = ./xin;
          mode = "test";
          nativeBuildInputs = with pkgs; [ pkg-config ];
          buildInputs = with pkgs; [ hdf5 ];
          PYO3_PYTHON = "${python314}/bin/python3";
        };

        defaultPackage = packages.xin;

        apps.xin = utils.lib.mkApp { drv = packages.xin; };
        defaultApp = apps.xin;

        devShell = pkgs.mkShell {
          shellHook = ''
            #export RUSTFLAGS="-C link-arg=-fuse-ld=mold"
            export XIN_BOOTSTRAP=${pkgs.pkgsStatic.busybox}/bin/busybox
            export PYO3_PYTHON=${python314}/bin/python3
            export XIN_REPO=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
          '';
          nativeBuildInputs = [
            cargo-anywhere # first: shadows rust's cargo
            pkgs.bacon
            pkgs.bubblewrap
            pkgs.cargo-llvm-cov # cargo-testmap needs it
            pkgs.cargo-mutants # tools/mutants.sh
            pkgs.cargo-nextest
            cargo-testmap # tools/coverage.sh
            #pkgs.mold
            #pkgs.pkg-config
            pkgs.ripgrep
            mypython
            rust
            hugo-pinned
            pkgs.quint # the resolution model, docs/resolution.qnt (D-146)
          ];
          # buildInputs = [
          #   # xin's build-sandbox bootstrap: a full static busybox
          #   pkgs.pkgsStatic.busybox
          # ];
        };
      }
    )
    // {
      # NixOS: `imports = [ xin.nixosModules.default ]; programs.xin.enable = true;`
      nixosModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.programs.xin;
        in
        {
          options.programs.xin = {
            enable = lib.mkEnableOption "xin, the scientific build system, with shell completion";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.xin;
              defaultText = lib.literalExpression "xin.packages.\${pkgs.stdenv.hostPlatform.system}.xin";
              description = "The xin package.";
            };
            delegateCgroups = lib.mkOption {
              type = lib.types.bool;
              default = true;
              description = ''
                Let user sessions divide their own CPUs, memory and IO among processes
                (systemd `Delegate=` on `user@.service`), so that xin pins each job to the CPUs
                it asks for. Without `cpuset`, xin falls back to a CPU-time cap and warns.
                It only lets each user divide their own resources: harmless to others.
                Takes effect when a user's manager restarts (log out and in again).
              '';
            };
          };

          config = lib.mkIf cfg.enable {
            # bash and zsh completion come with the package (share/bash-completion,
            # share/zsh/site-functions), and fish's (share/fish/vendor_completions.d) where
            # programs.fish is enabled.
            environment.systemPackages = [ cfg.package ];
            # Jobs run in bubblewrap (in the package): unprivileged user namespaces, which
            # NixOS allows by default. Tools come from Nix: the daemon NixOS runs.
            systemd.services."user@".serviceConfig.Delegate = lib.mkIf cfg.delegateCgroups "cpu cpuset io memory pids";
          };
        };
    };
}
