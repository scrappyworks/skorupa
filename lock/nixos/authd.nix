# Socket-activated `skorupa-authd` as its own account (REQ-AUTH-010,
# REQ-AUTH-021).
#
# The compositor connects to the socket as `user`; each connection starts a
# fresh `skorupa-authd` as `skorupa-authd`, with that connection as stdin and
# no network, capabilities or D-Bus. That account is the only one the
# `pwcheck` socket admits, so processes of `user` reach a password check only
# through the attempt rules of `authd`.
{ config, lib, ... }:
let
  cfg = config.services.skorupa-authd;
in
{
  imports = [ ./pwcheck.nix ];

  options.services.skorupa-authd = {
    enable = lib.mkEnableOption "the Skorupa authentication broker";
    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing `skorupa-authd`.";
    };
    user = lib.mkOption {
      type = lib.types.strMatching "[a-z_][a-z0-9_-]*";
      description = "The session account whose compositor may connect.";
    };
    socket = lib.mkOption {
      type = lib.types.path;
      default = "/run/skorupa-authd.sock";
      description = "Where the compositor connects.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = config.services.skorupa-pwcheck.enable;
        message = "skorupa-authd needs services.skorupa-pwcheck.";
      }
      {
        # A mismatch would let one account's password unlock another's session.
        assertion = !config.services.skorupa-pwcheck.enable || cfg.user == config.services.skorupa-pwcheck.user;
        message = "services.skorupa-authd.user must equal services.skorupa-pwcheck.user.";
      }
    ];
    users.users.skorupa-authd = {
      isSystemUser = true;
      group = "skorupa-authd";
      description = "Skorupa authentication broker";
    };
    users.groups.skorupa-authd = { };
    services.skorupa-pwcheck.client = "skorupa-authd";

    systemd.sockets.skorupa-authd = {
      wantedBy = [ "sockets.target" ];
      socketConfig = {
        ListenStream = cfg.socket;
        Accept = true;
        SocketUser = cfg.user;
        SocketMode = "0600";
        # A bounded number of compositor connections, one instance each.
        MaxConnections = 4;
      };
    };

    systemd.services."skorupa-authd@".serviceConfig = {
      ExecStart = "${cfg.package}/bin/skorupa-authd";
      User = "skorupa-authd";
      StandardInput = "socket";
      StandardOutput = "null";
      StandardError = "journal";
      CapabilityBoundingSet = "";
      AmbientCapabilities = "";
      NoNewPrivileges = true;
      LimitCORE = 0;
      # No network of any kind (REQ-AUTH-010); path sockets stay reachable.
      PrivateNetwork = true;
      RestrictAddressFamilies = [ "AF_UNIX" ];
      PrivateTmp = true;
      PrivateDevices = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      ProtectKernelTunables = true;
      ProtectKernelModules = true;
      ProtectControlGroups = true;
      RestrictNamespaces = true;
      RestrictRealtime = true;
      MemoryDenyWriteExecute = true;
      LockPersonality = true;
      SystemCallArchitectures = "native";
    };
  };
}
