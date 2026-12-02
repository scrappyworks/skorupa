# The installed pwcheck socket and unit (REQ-AUTH-006, REQ-AUTH-021) in a NixOS guest.
{ pkgs, worker }:
pkgs.testers.runNixOSTest {
  name = "skorupa-pwcheck-socket";
  globalTimeout = 300;
  nodes.machine = {
    imports = [ ../../lock/nixos/pwcheck.nix ];
    users.users.probe = { isNormalUser = true; uid = 1000; };
    users.users.other = { isNormalUser = true; uid = 1001; };
    users.users.broker = { isSystemUser = true; uid = 1002; group = "broker"; };
    users.groups.broker = { };
    services.skorupa-pwcheck = {
      enable = true;
      package = worker;
      user = "probe";
      client = "broker";
    };
  };

  testScript = ''
    machine.wait_for_unit("sockets.target")
    print(machine.succeed("${pkgs.python3}/bin/python ${./pwcheck-socket.py}"), end="")
    # The unit, not the binary, removes privilege; check what it asks for.
    show = machine.succeed(
        "systemctl show skorupa-pwcheck@probe.service"
        " -p User -p CapabilityBoundingSet -p AmbientCapabilities -p NoNewPrivileges"
    )
    for line in ("User=root", "CapabilityBoundingSet=\n", "AmbientCapabilities=\n",
                 "NoNewPrivileges=yes"):
        assert line in show + "\n", (line, show)
  '';
}
