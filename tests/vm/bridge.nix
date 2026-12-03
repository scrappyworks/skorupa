# The real skorupa-bridge binary against real logind and the service manager's
# descriptor store (REQ-LOCK-018, REQ-LOCK-024, REQ-LOCK-026, REQ-LOCK-027): a
# stand-in compositor speaks the bridge frames on the bridge's stdin stream.
{ pkgs, bridge }:

let
  dir = "/run/bridge";
  compositor = pkgs.writeShellScriptBin "skorupa-bridge-compositor" ''
    exec ${pkgs.python3}/bin/python ${./bridge-compositor.py} ${dir}
  '';
  launch = pkgs.writeShellScriptBin "skorupa-bridge-launch" ''
    exec ${pkgs.python3}/bin/python ${./bridge-launch.py} ${pkgs.lib.getExe bridge}
  '';
in
pkgs.testers.runNixOSTest {
  name = "skorupa-bridge";
  globalTimeout = 400;
  nodes.machine = { lib, pkgs, ... }: {
    users.users.alice = { isNormalUser = true; uid = 1000; linger = true; };
    services.getty.autologinUser = "alice";
    security.polkit.enable = true;
    security.polkit.extraConfig = ''
      polkit.addRule(function (action, subject) {
        if (action.id == "org.freedesktop.login1.inhibit-delay-sleep" && subject.user == "alice")
          return polkit.Result.YES;
      });
    '';
    services.logind.settings.Login.InhibitDelayMaxSec = 60;
    systemd.tmpfiles.rules = [ "d ${dir} 0755 root root -" ];
    systemd.services.fake-compositor = {
      serviceConfig.ExecStart = "${compositor}/bin/skorupa-bridge-compositor";
    };
    systemd.user.services.bridge = {
      unitConfig.ConditionUser = "alice";
      serviceConfig = {
        ExecStart = "${launch}/bin/skorupa-bridge-launch";
        NotifyAccess = "main";
        FileDescriptorStoreMax = 1;
        Restart = "always";
        RestartSec = "250ms";
      };
    };
    # logind's real asynchronous suspend job, without sleeping the VM.
    systemd.services.systemd-suspend.serviceConfig.ExecStart = lib.mkForce
      [ "" "${pkgs.runtimeShell} -c 'touch ${dir}/suspend'" ];
    environment.systemPackages = [ pkgs.python3 ];
  };
  testScript = builtins.readFile ./bridge.py;
}
