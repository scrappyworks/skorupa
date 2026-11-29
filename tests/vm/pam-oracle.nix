{ pkgs }:

let
  probe = pkgs.writeShellScriptBin "skorupa-pam-probe" ''
    exec ${pkgs.python3}/bin/python ${./pam-probe.py} ${pkgs.pamtester}/bin/pamtester ${pkgs.shadow}/bin
  '';
in
pkgs.testers.runNixOSTest {
  name = "skorupa-pam-oracle";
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
      environment.systemPackages = [ probe ];
    };

  testScript = ''
    machine.wait_for_unit("multi-user.target")
    print(machine.succeed("skorupa-pam-probe"), end="")
  '';
}
