{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.mac-mgmt-runner;
  settingsFormat = pkgs.formats.toml { };
  configFile = settingsFormat.generate "mac-mgmt-runner.toml" cfg.settings;
in
{
  options.services.mac-mgmt-runner = {
    enable = lib.mkEnableOption "mac-mgmt fleet runner";

    package = lib.mkPackageOption pkgs "mac-mgmt-runner" { };

    settings = lib.mkOption {
      type = settingsFormat.type;
      default = { };
      description = ''
        Runner configuration as a Nix attribute set. Rendered to a TOML file
        and passed to the daemon via --config.

        The runner reads exactly one secret from its environment:
        `RUNNER_API_TOKEN` (used when `api.token` is unset, e.g. via
        `environmentFile`). Everything else — `mgmt.admin_token`,
        `cloud_api_keys`, `sentry.dsn` — comes from this config alone and
        therefore lands world-readable in the Nix store. There is no
        placeholder substitution: a value written here is taken literally.
      '';
      example = lib.literalExpression ''
        {
          mgmt = {
            url = "https://mgmt.example.com";
            # Config-only: this value ends up in the (world-readable) Nix store.
            admin_token = "paste-the-real-token";
            organization_id = "00000000-0000-0000-0000-000000000000";
          };
          incus = {
            url = "https://incus.example:8443";
            client_cert = "/var/lib/mac-mgmt-runner/incus-client.crt";
            client_key  = "/var/lib/mac-mgmt-runner/incus-client.key";
          };
          matrix.ollama_model = "smollm2:1.7b";
          # api.token is deliberately absent: supply RUNNER_API_TOKEN through
          # environmentFile instead, so the API token stays out of the store.
        }
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = ''
        File containing environment variables for the service, as KEY=VALUE
        lines, passed to the unit as an additional systemd EnvironmentFile.

        The runner reads only `RUNNER_API_TOKEN` from its environment, so that
        token is the only secret this file can keep out of the Nix store. The
        admin token, cloud API keys and the Sentry DSN come from `settings`
        and are therefore world-readable there.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Open the runner's local HTTP API port (api.port) in the firewall.
        Usually left false — the API is meant to be reached only by the
        operator over SSH / a local socket.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "mac-mgmt-runner";
      description = "System user the runner runs as.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "mac-mgmt-runner";
      description = "System group the runner runs as.";
    };
  };

  config = lib.mkIf cfg.enable {
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      home = "/var/lib/mac-mgmt-runner";
      createHome = true;
    };
    users.groups.${cfg.group} = { };

    systemd.services.mac-mgmt-runner = {
      description = "mac-mgmt fleet runner";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        ExecStart = "${lib.getExe cfg.package} --config ${configFile} daemon";
        Restart = "on-failure";
        RestartSec = 5;

        User = cfg.user;
        Group = cfg.group;
        StateDirectory = "mac-mgmt-runner";
        WorkingDirectory = "/var/lib/mac-mgmt-runner";

        # Hardening
        CapabilityBoundingSet = "";
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateTmp = true;
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectSystem = "strict";
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        SystemCallArchitectures = "native";
      } // lib.optionalAttrs (cfg.environmentFile != null) {
        EnvironmentFile = cfg.environmentFile;
      };
    };

    # Sensible defaults that are stable across upgrades — state path under
    # the systemd StateDirectory, HTTP API bound to loopback.
    services.mac-mgmt-runner.settings = {
      api.bind = lib.mkDefault "127.0.0.1";
      api.port = lib.mkDefault 9400;
      fleet.state_path = lib.mkDefault "/var/lib/mac-mgmt-runner/state.json";
    };

    networking.firewall = lib.mkIf cfg.openFirewall {
      allowedTCPPorts =
        let
          port = cfg.settings.api.port or 9400;
        in
          [ port ];
    };
  };
}
