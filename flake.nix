{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    flake-utils.url = "github:SpiralP/nix-flake-utils";
  };

  outputs =
    inputs@{ flake-utils, ... }:
    flake-utils.lib.makeOutputs inputs (
      {
        lib,
        pkgs,
        makeRustPackage,
        dev,
        ...
      }:
      let
        src = ./.;

        args = {
          inherit src;

          nativeBuildInputs = with pkgs; [
            pkg-config
            rustPlatform.bindgenHook
          ];

          useNextest = true;

          # nixpkgs' cargo-setup-hook exports AWS_LC_SYS_USE_SYSTEM=1, which
          # hard-fails because aws-lc is not in buildInputs. The crate then
          # statically links its vendored AWS-LC, keeping the .so self-contained.
          dontCargoUseSystemLibs = true;
        };
      in
      {
        inherit src;

        default = makeRustPackage pkgs (self: args);
        debug = makeRustPackage pkgs (
          self:
          args
          // {
            buildType = "debug";
            hardeningDisable = [ "all" ];
          }
        );
      }
    );
}
