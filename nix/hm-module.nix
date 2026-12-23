self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.glossa;
  defaultPackage = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
in
{
  options.programs.glossa = {
    enable = lib.mkEnableOption "glossa floating translator";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      defaultText = lib.literalExpression "inputs.glossa.packages.\${pkgs.stdenv.hostPlatform.system}.default";
      description = "The glossa package to install.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
  };
}
