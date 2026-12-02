# Socket-activated `skorupa-pwcheck` for one account (REQ-AUTH-006).
#
# Only `client` can connect. Each connection starts a fresh worker as root
# with no capabilities, which reads one request and replies with one byte.
{ config, lib, ... }:
let
  cfg = config.services.skorupa-pwcheck;
  modules = "${config.security.pam.package}/lib/security";
in
{
  options.services.skorupa-pwcheck = {
    enable = lib.mkEnableOption "the Skorupa password check worker";
    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing `skorupa-pwcheck`.";
    };
    user = lib.mkOption {
      type = lib.types.strMatching "[a-z_][a-z0-9_-]*";
      description = "The account the worker checks.";
    };
    client = lib.mkOption {
      type = lib.types.strMatching "[a-z_][a-z0-9_-]*";
      default = cfg.user;
      defaultText = lib.literalExpression "config.services.skorupa-pwcheck.user";
      description = ''
        The one account that may connect (REQ-AUTH-021). Set it to the
        account `skorupa-authd` runs as, so that processes of the checked
        account cannot ask for password checks themselves.
      '';
    };
    service = lib.mkOption {
      type = lib.types.strMatching "[a-z0-9-]{1,64}";
      default = "skorupa-lock";
      description = "PAM service name. Must not be `other`.";
    };
    stack = lib.mkOption {
      type = lib.types.lines;
      default = ''
        auth required ${modules}/pam_unix.so
        account required ${modules}/pam_unix.so
      '';
      description = "The service's complete stack, read from /etc/skorupa/pam.d.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.service != "other";
        message = "skorupa-pwcheck must use a named PAM service.";
      }
      {
        # pwcheck never reads /etc/pam.d, so rules declared there for this
        # service would be ignored without a word (REQ-AUTH-005).
        assertion = !(config.security.pam.services ? ${cfg.service});
        message = "security.pam.services.${cfg.service} has no effect on skorupa-pwcheck; move its rules to services.skorupa-pwcheck.stack.";
      }
    ];
    # pwcheck reads only this directory, which has no `other` fallback.
    environment.etc."skorupa/pam.d/${cfg.service}".text = cfg.stack;

    systemd.sockets.skorupa-pwcheck = {
      wantedBy = [ "sockets.target" ];
      socketConfig = {
        ListenStream = "/run/skorupa-pwcheck.sock";
        Accept = true;
        SocketUser = cfg.client;
        SocketMode = "0600";
        # One check at a time; systemd refuses further peers meanwhile.
        MaxConnections = 1;
      };
    };

    # A switch does not restart a changed socket unit, which would leave the
    # previous client connected. This unit restarts the socket when it changes.
    systemd.services.skorupa-pwcheck-owner = {
      description = "Apply the owner of the pwcheck socket";
      wantedBy = [ "multi-user.target" ];
      after = [ "skorupa-pwcheck.socket" ];
      restartTriggers = [ cfg.client ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${config.systemd.package}/bin/systemctl restart skorupa-pwcheck.socket";
      };
    };

    systemd.services."skorupa-pwcheck@".serviceConfig = {
      ExecStart = "${cfg.package}/bin/skorupa-pwcheck ${cfg.service} ${cfg.user}";
      User = "root";
      StandardInput = "socket";
      StandardOutput = "null";
      StandardError = "journal";
      CapabilityBoundingSet = "";
      AmbientCapabilities = "";
      NoNewPrivileges = true;
      LimitCORE = 0;
      # The worker's read deadline does not bound PAM; this does.
      RuntimeMaxSec = 10;
      # A module that ignores SIGTERM must not hold the only slot for long.
      TimeoutStopSec = 1;
      PrivateTmp = true;
      PrivateDevices = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictAddressFamilies = [ "AF_UNIX" ];
      RestrictNamespaces = true;
      LockPersonality = true;
      SystemCallArchitectures = "native";
    };
  };
}
