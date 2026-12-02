# Evaluates the pwcheck NixOS module without booting a guest (REQ-AUTH-005).
# Rules declared under security.pam.services for the pwcheck service would be
# ignored, because pwcheck reads only /etc/skorupa/pam.d; the module must
# refuse such a configuration instead of running a weaker stack.
{ pkgs, worker }:
let
  failedAssertions =
    extra:
    let
      system = pkgs.nixos {
        imports = [
          ../../lock/nixos/pwcheck.nix
          extra
        ];
        boot.loader.grub.enable = false;
        fileSystems."/" = {
          device = "none";
          fsType = "tmpfs";
        };
        system.stateVersion = pkgs.lib.trivial.release;
        users.users.probe.isNormalUser = true;
        services.skorupa-pwcheck = {
          enable = true;
          package = worker;
          user = "probe";
        };
      };
    in
    map (a: a.message) (builtins.filter (a: !a.assertion) system.config.assertions);
  plain = failedAssertions { };
  shadowed = failedAssertions { security.pam.services.skorupa-lock = { }; };
  mentions = needle: builtins.any (pkgs.lib.hasInfix needle);
in
assert plain == [ ];
assert mentions "security.pam.services.skorupa-lock" shadowed;
pkgs.runCommand "skorupa-pwcheck-module" { } "touch $out"
