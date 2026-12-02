# Lock to unlock through the real compositor lock, authd logic, pwcheck and
# Linux-PAM (REQ-AUTH-001, REQ-AUTH-003, REQ-AUTH-005). A guest helper stands
# in for `lock/ui` on the credential channel.
{ pkgs, compositor, authd, worker }:

let
  control = "/run/skorupa-lock-vm";
  credential = pkgs.writeShellScriptBin "skorupa-vm-credential" ''
    exec ${pkgs.python3}/bin/python ${./authd-credential.py} ${control} "$@"
  '';
in
pkgs.testers.runNixOSTest {
  name = "skorupa-authd-session";
  globalTimeout = 300;

  nodes.machine = { pkgs, ... }: {
    imports = [ ../../lock/nixos/pwcheck.nix ];
    users.users.alice = { isNormalUser = true; uid = 1000; };
    services.getty.autologinUser = "alice";
    services.skorupa-pwcheck = {
      enable = true;
      package = worker;
      user = "alice";
    };
    hardware.graphics.enable = true;
    systemd.tmpfiles.rules = [ "d ${control} 0700 alice users -" ];
    environment.systemPackages = [ credential ];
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
          authd-seat ${control} ${pkgs.lib.getExe authd}
      fi
    '';
  };

  testScript = ''
    control = "${control}"
    machine.succeed("skorupa-vm-credential set")
    machine.wait_for_file(f"{control}/phase-locked")

    with subtest("wrong password keeps the session locked"):
        machine.wait_for_file(f"{control}/challenge-1")
        machine.succeed("skorupa-vm-credential send wrong")
        machine.wait_for_file(f"{control}/verdict-1-denied")
        machine.succeed(f"test ! -e {control}/phase-unlocked")

    with subtest("correct password on the next attempt unlocks"):
        machine.wait_for_file(f"{control}/challenge-2")
        machine.succeed("skorupa-vm-credential send correct")
        machine.wait_for_file(f"{control}/verdict-2-granted")
        machine.wait_for_file(f"{control}/phase-unlocked")
  '';
}
