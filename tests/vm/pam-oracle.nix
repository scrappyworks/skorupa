{
  pkgs,
  candidate ? null,
  worker ? null,
}:

assert candidate == null || worker == null;

let
  targetArgs =
    if worker != null then
      " --worker " + pkgs.lib.escapeShellArg (pkgs.lib.getExe worker)
    else
      pkgs.lib.optionalString (candidate != null) (
        " --candidate " + pkgs.lib.escapeShellArg (pkgs.lib.getExe candidate)
      );
  # pam_exec receives no password (no expose_authtok); it records only that
  # the authentication stack was reached, not whether authentication worked.
  markAuth = pkgs.writeShellScript "skorupa-pam-mark-auth" ''
    : > "/run/skorupa-pam-auth-$1"
  '';
  probe = pkgs.writeShellScriptBin "skorupa-pam-probe" ''
    exec ${pkgs.python3}/bin/python ${./pam-probe.py} ${pkgs.pamtester}/bin/pamtester ${pkgs.shadow}/bin${targetArgs}
  '';
in
pkgs.testers.runNixOSTest {
  name =
    if worker != null then
      "skorupa-pwcheck"
    else if candidate != null then
      "skorupa-pam-candidate"
    else
      "skorupa-pam-oracle";
  # The guest boots before running serial setup, oracle and optional target
  # commands. Each command may use up to 15 seconds (13 base, 28 with worker).
  globalTimeout = if candidate != null || worker != null then 600 else 300;
  nodes.machine = { config, ... }:
    let
      modules = "${config.security.pam.package}/lib/security";
      password = "auth requisite ${modules}/pam_unix.so";
    in
    {
      users.users.probe = { isNormalUser = true; uid = 1000; };
      security.pam.services = {
        skorupa-oracle-unix.text = ''
          ${password}
          account requisite ${modules}/pam_unix.so
        '';
        skorupa-oracle-deny.text = ''
          ${password}
          account requisite ${modules}/pam_deny.so
        '';
        skorupa-oracle-fault.text = ''
          ${password}
          account requisite ${modules}/pam_debug.so acct=system_err
        '';
      }
      // pkgs.lib.optionalAttrs (worker != null) {
        skorupa-oracle-transport.text = ''
          auth requisite ${modules}/pam_exec.so quiet type=auth ${markAuth} transport
          ${password}
          account requisite ${modules}/pam_unix.so
        '';
        # REQ-AUTH-005: no account group; /etc/pam.d/other would supply one.
        skorupa-oracle-auth-only.text = ''
          ${password}
        '';
        skorupa-oracle-no-prompt.text = ''
          auth requisite ${modules}/pam_exec.so quiet type=auth ${markAuth} no-prompt
          auth requisite ${modules}/pam_debug.so auth=success
          account requisite ${modules}/pam_unix.so
        '';
        # Only the disposable guest has a password-checking fallback. A worker
        # must reject a missing named stack even when Linux-PAM can fall back.
        other.text = ''
          auth requisite ${modules}/pam_exec.so quiet type=auth ${markAuth} fallback
          ${password}
          account requisite ${modules}/pam_unix.so
        '';
      };
      # The worker reads only /etc/skorupa/pam.d: the named fixtures, no `other`.
      environment.etc = pkgs.lib.mapAttrs' (
        name: service: pkgs.lib.nameValuePair "skorupa/pam.d/${name}" { inherit (service) text; }
      ) (pkgs.lib.filterAttrs (name: _: pkgs.lib.hasPrefix "skorupa-oracle-" name) config.security.pam.services);
      environment.systemPackages = [ probe ];
    };

  testScript = ''
    machine.wait_for_unit("multi-user.target")
    print(machine.succeed("skorupa-pam-probe"), end="")
  '';
}
