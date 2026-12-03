# Lock to unlock through the real compositor lock, the authd process, pwcheck and
# Linux-PAM (REQ-AUTH-001, REQ-AUTH-003, REQ-AUTH-005, REQ-AUTH-010, REQ-AUTH-018, REQ-AUTH-020, REQ-AUTH-021). A guest
# helper stands in for `lock/ui` on the credential channel.
{ pkgs, compositor, authd, seat, worker }:

let
  control = "/run/skorupa-lock-vm";
  credential = pkgs.writeShellScriptBin "skorupa-vm-credential" ''
    exec ${pkgs.python3}/bin/python ${./authd-credential.py} ${control} "$@"
  '';
  canaryScan = pkgs.writeShellScriptBin "skorupa-vm-canary-scan" ''
    exec ${pkgs.python3}/bin/python ${./canary-scan.py}
  '';
in
pkgs.testers.runNixOSTest {
  name = "skorupa-authd-session";
  globalTimeout = 480;

  nodes.machine = { pkgs, ... }: {
    imports = [ ../../lock/nixos/pwcheck.nix ../../lock/nixos/authd.nix ];
    users.users.alice = { isNormalUser = true; uid = 1000; };
    services.getty.autologinUser = "alice";
    services.skorupa-pwcheck = {
      enable = true;
      package = worker;
      user = "alice";
    };
    services.skorupa-authd = {
      enable = true;
      package = authd;
      user = "alice";
    };
    hardware.graphics.enable = true;
    systemd.tmpfiles.rules = [ "d ${control} 0700 alice users -" ];
    environment.systemPackages = [ credential canaryScan ];
    virtualisation = {
      cores = 2;
      memorySize = 2048;
      qemu.options = [ "-vga" "none" "-device" "virtio-gpu-pci" ];
    };
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ]; then
        export LIBSEAT_BACKEND=logind LIBGL_ALWAYS_SOFTWARE=1
        export LD_LIBRARY_PATH=${pkgs.libglvnd}/lib:/run/opengl-driver/lib
        exec systemd-cat --identifier=skorupa ${compositor}/bin/skorupa-lock-vm \
          authd-seat ${control} ${pkgs.lib.getExe seat}
      fi
    '';
  };

  testScript = ''
    import shlex
    control = "${control}"
    machine.wait_for_unit("sockets.target")
    machine.succeed("skorupa-vm-credential set")
    machine.wait_for_file(f"{control}/phase-1-locked")

    with subtest("wrong password keeps the session locked"):
        machine.wait_for_file(f"{control}/challenge-1")
        # The verdicts below come from the real broker process.
        machine.succeed("pgrep -x skorupa-authd")
        machine.succeed("skorupa-vm-credential send wrong 1")
        machine.wait_for_file(f"{control}/verdict-1-denied")
        machine.succeed(f"test ! -e {control}/phase-2-unlocked")

    with subtest("a credential for a retired attempt reaches nothing"):
        machine.wait_for_file(f"{control}/challenge-2")
        machine.fail("skorupa-vm-credential send correct 1")
        machine.succeed(f"test ! -e {control}/credential-1.sock")
        machine.succeed(f"test ! -e {control}/verdict-2-granted")
        machine.succeed(f"test ! -e {control}/phase-2-unlocked")

    with subtest("correct password on the next attempt unlocks"):
        machine.succeed("skorupa-vm-credential send correct 2")
        machine.wait_for_file(f"{control}/verdict-2-granted")
        machine.wait_for_file(f"{control}/phase-2-unlocked")

    with subtest("an expired account stays locked with the correct password"):
        machine.succeed("chage -E 0 alice")
        machine.succeed(f"touch {control}/lock-1")
        machine.wait_for_file(f"{control}/phase-3-locked")
        machine.wait_for_file(f"{control}/challenge-3")
        machine.succeed("skorupa-vm-credential send correct 3")
        machine.wait_for_file(f"{control}/verdict-3-denied")
        # The denial must come from the account check, not a worker failure.
        machine.wait_until_succeeds("journalctl --no-pager -g 'account alice has expired'", timeout=10)
        machine.succeed(f"test ! -e {control}/phase-4-unlocked")

    with subtest("an unavailable checker keeps the session locked"):
        machine.succeed("chage -E -1 alice")
        machine.succeed("systemctl stop skorupa-pwcheck.socket")
        machine.wait_for_file(f"{control}/challenge-4")
        machine.succeed("skorupa-vm-credential send correct 4")
        machine.wait_for_file(f"{control}/verdict-4-denied")
        machine.succeed(f"test ! -e {control}/phase-4-unlocked")

    with subtest("the restored account unlocks on the next attempt"):
        machine.succeed("systemctl start skorupa-pwcheck.socket")
        machine.wait_for_file(f"{control}/challenge-5")
        machine.succeed("skorupa-vm-credential send correct 5")
        machine.wait_for_file(f"{control}/verdict-5-granted")
        machine.wait_for_file(f"{control}/phase-4-unlocked")

    with subtest("a credential after the attempt deadline is never checked"):
        machine.succeed(f"touch {control}/lock-2")
        machine.wait_for_file(f"{control}/phase-5-locked")
        machine.wait_for_file(f"{control}/challenge-6")
        # Past the gateway's 25 s connection limit, before the compositor's 30 s.
        machine.sleep(27)
        machine.fail("skorupa-vm-credential send correct 6")
        machine.succeed(f"test ! -e {control}/credential-6.sock")
        machine.wait_for_file(f"{control}/challenge-7")
        machine.succeed(f"test -z \"$(ls {control} | grep '^verdict-6-')\"")
        machine.succeed(f"test ! -e {control}/phase-6-unlocked")
        machine.succeed("skorupa-vm-credential send correct 7")
        machine.wait_for_file(f"{control}/verdict-7-granted")
        machine.wait_for_file(f"{control}/phase-6-unlocked")

    with subtest("the session account cannot ask pwcheck itself"):
        probe = (
            "import socket\n"
            "try:\n"
            "    socket.socket(socket.AF_UNIX).connect('/run/skorupa-pwcheck.sock')\n"
            "    print('connected')\n"
            "except PermissionError:\n"
            "    print('refused')\n"
        )
        machine.succeed(f"printf %s {shlex.quote(probe)} > /tmp/probe.py")
        out = machine.succeed("su alice -s ${pkgs.python3}/bin/python -c 'exec(open(\"/tmp/probe.py\").read())'")
        assert out.strip() == "refused", out

    with subtest("the broker runs as its own account with no network or capabilities"):
        machine.wait_until_succeeds("pgrep -u skorupa-authd -x skorupa-authd")
        pid = machine.succeed("pgrep -u skorupa-authd -x skorupa-authd").split()[0]
        assert machine.succeed(f"stat -c %U /proc/{pid}").strip() == "skorupa-authd"
        assert int(machine.succeed(f"awk '/CapEff/ {{print $2}}' /proc/{pid}/status"), 16) == 0
        assert machine.succeed(f"awk 'NR>2 {{print $1}}' /proc/{pid}/net/dev").split() == ["lo:"]

    with subtest("the password appears in no log, argument, environment or file"):
        # The scan must see a planted copy, or a clean result proves nothing.
        # An assignment prefix puts it in the environment only, never in argv.
        machine.succeed('(PLANTED="$(cat /run/skorupa-vm-password)" sleep 60 >/dev/null 2>&1 &)')
        machine.wait_until_succeeds("pgrep -x sleep")
        status, report = machine.execute("skorupa-vm-canary-scan")
        assert status == 1 and "/environ" in report, "the scan missed the planted copy"
        machine.succeed("pkill -x sleep")
        machine.wait_until_fails("pgrep -x sleep")
        machine.succeed("skorupa-vm-canary-scan")
  '';
}
