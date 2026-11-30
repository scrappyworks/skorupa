# Companion to the Nixpkgs Sway VM test. Boot the packaged locker on KMS,
# without bringing the reference compositor or locker into Skorupa.
# Run: kolejka -g vm -- nix build --impure --no-link -f tests/vm/swaylock-reference.nix
let
  project = builtins.getFlake "path:${toString ../..}";
  pkgs = import project.inputs.nixpkgs { system = "x86_64-linux"; };
  runtime = "/run/skorupa-swaylock-reference";
  fixture = pkgs.writeShellScriptBin "swaylock-fixture" ''
    exec ${pkgs.python3}/bin/python ${./swaylock-fixture.py} "$@"
  '';
  locker = pkgs.writeShellScript "swaylock-reference-lock" ''
    ${pkgs.swaylock}/bin/swaylock --config /dev/null --color 000000 \
      --indicator-radius 50 --indicator-thickness 10 --font-size 24 \
      --inside-wrong-color ff00ff --ready-fd 3 3>${runtime}/client/lock-ready
    echo "$?" >${runtime}/client/locker-exit
  '';
  swayConf = pkgs.writeText "swaylock-reference-sway.conf" ''
    output * bg #224466 solid_color
    for_window [app_id="pam-reference"] floating enable, resize set 480 240, move position center
    exec ${pkgs.foot}/bin/foot --app-id=pam-reference --override=colors-dark.background=662244 --override=colors-light.background=662244 ${fixture}/bin/swaylock-fixture client
  '';
in
pkgs.testers.runNixOSTest {
  name = "skorupa-swaylock-reference";
  globalTimeout = 150;
  extraPythonPackages = packages: [ packages.pillow ];

  nodes.machine = { config, ... }: {
    users.users.alice = { isNormalUser = true; uid = 1000; };
    services.getty.autologinUser = "alice";
    programs.sway = { enable = true; xwayland.enable = false; extraPackages = [ pkgs.swaybg ]; };
    programs.ydotool.enable = true;
    hardware.graphics.enable = true;
    fonts.packages = [ pkgs.dejavu_fonts ];
    environment.systemPackages = [ fixture pkgs.swaylock ];
    environment.variables.SWAYSOCK = "${runtime}/client/sway.sock";
    environment.etc."skorupa-swaylock-reference-launch".source = locker;
    systemd.tmpfiles.rules = [
      "d ${runtime} 0755 root root -"
      "d ${runtime}/client 0700 alice users -"
      "d ${runtime}/fixture 0700 root root -"
    ];
    security.pam.services.swaylock.text = let modules = "${config.security.pam.package}/lib/security"; in ''
      auth requisite ${modules}/pam_unix.so nodelay
      auth optional ${modules}/pam_exec.so quiet type=auth ${fixture}/bin/swaylock-fixture pam-success
      account requisite ${modules}/pam_unix.so
    '';
    virtualisation = {
      cores = 2;
      memorySize = 2048;
      qemu.options = [ "-vga" "none" "-device" "virtio-gpu-pci" ];
    };
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ]; then
        export WLR_RENDERER=pixman
        exec sway --config ${swayConf}
      fi
    '';
  };

  testScript = builtins.readFile ./swaylock-reference.py;
}
