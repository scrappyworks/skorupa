{ pkgs, candidate ? null }:

let
  candidateArg = pkgs.lib.optionalString (candidate != null) (
    " " + pkgs.lib.escapeShellArg (pkgs.lib.getExe candidate)
  );
  probe = pkgs.writeShellScriptBin "skorupa-pam-probe" ''
    exec ${pkgs.python3}/bin/python ${./pam-probe.py} ${pkgs.pamtester}/bin/pamtester ${pkgs.shadow}/bin${candidateArg}
  '';
in
pkgs.testers.runNixOSTest {
  name = if candidate == null then "skorupa-pam-oracle" else "skorupa-pam-candidate";
  globalTimeout = 180;
  nodes.machine = { config, ... }:
    let
      modules = "${config.security.pam.package}/lib/security";
      password = "auth requisite ${modules}/pam_unix.so";
    in
    {
      users.users.probe = { isNormalUser = true; uid = 1000; };
      security.pam.services.skorupa-oracle-unix.text = ''
        ${password}
        account requisite ${modules}/pam_unix.so
      '';
      security.pam.services.skorupa-oracle-deny.text = ''
        ${password}
        account requisite ${modules}/pam_deny.so
      '';
      security.pam.services.skorupa-oracle-fault.text = ''
        ${password}
        account requisite ${modules}/pam_debug.so acct=system_err
      '';
      environment.systemPackages = [ probe ];
    };

  testScript = ''
    machine.wait_for_unit("multi-user.target")
    print(machine.succeed("skorupa-pam-probe"), end="")
  '';
}
