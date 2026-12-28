{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, rust-overlay, crane, flake-utils }: 
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };

        toolchain = pkgs.rust-bin.selectLatestNightlyWith (toolchain: toolchain.default.override {
          extensions = [ "rust-src" "rust-analyzer" ];
        });

        craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

        common_args = {
          src = ./.;
          doCheck = false;

          buildInputs = [ ];
          nativeBuildInputs = [ ];
        };

        deps_only = craneLib.buildDepsOnly common_args;
        pcotool = craneLib.buildPackage (common_args // {
          cargoArtifacts = deps_only;
        });

        crontab_file = pkgs.writeText "crontab" ''
          0 6 * * *  ${pcotool}/bin/pcotool
        '';

        container = pkgs.dockerTools.buildLayeredImage {
          name = "pcotool";
          tag = "latest";
          contents = [ pkgs.bash ];

          config = {
            Cmd = [
              "${pkgs.supercronic}/bin/supercronic" "${crontab_file}"
            ];
            Env = [
              "NO_COLOR=1"
              "RUST_LOG=pcotool=debug"
            ];
          };
        };

      in {
        devShell = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            jq bacon toolchain flyctl
          ];
        };
        packages = {
          inherit pcotool container;
          default = pcotool;
        };
      });
}
