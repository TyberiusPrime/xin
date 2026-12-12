{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/release-25.11";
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
        rust = pkgs.rust-bin.stable."1.93.1".default.override {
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
              # (Shell completion needs no files: `source <(COMPLETE=bash xin)`, D-96.)
              postInstall = (if builtins.isString (old.postInstall or null) then old.postInstall else "") + ''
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

        # Cross-check every xin export against anndata itself.
        # Runs via `nix flake check`.
        checks.pytest =
          pkgs.runCommand "xin-pytest"
            {
              buildInputs = [
                mypython
                packages.xin
              ];
              xin_BIN = "${packages.xin}/bin/xin";
            }
            ''
              export HOME="$TMPDIR"
              ${mypython}/bin/python -m pytest ${./tests} -q -p no:cacheprovider --tb=short
              touch "$out"
            '';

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
            pkgs.cargo-nextest
            #pkgs.mold
            #pkgs.pkg-config
            pkgs.ripgrep
            mypython
            rust
            hugo-pinned
          ];
          # buildInputs = [
          #   # xin's build-sandbox bootstrap: a full static busybox
          #   pkgs.pkgsStatic.busybox
          # ];
        };
      }
    );
}
