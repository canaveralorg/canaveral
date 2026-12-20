use crate::{Error, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Linux,
    MacOs,
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub platform: Platform,
    pub account: &'static str,
    pub binary: &'static str,
    pub definition: &'static str,
    pub service: &'static str,
    pub state: &'static str,
    pub runtime: &'static str,
    pub logs: Option<&'static str>,
    pub config: &'static str,
    pub manifest: &'static str,
    pub assets: &'static str,
}

pub const UNIT: &str = "canaveral-core.service";
pub const ENABLED: &str = "/etc/systemd/system/multi-user.target.wants/canaveral-core.service";
pub(crate) const SUPERVISOR_UNIT: &str = "canaveral-supervisor.service";
pub(crate) const SUPERVISOR_ENABLED: &str =
    "/etc/systemd/system/multi-user.target.wants/canaveral-supervisor.service";
pub const LABEL: &str = "com.canaveral.core";
pub const LAUNCH_TARGET: &str = "system/com.canaveral.core";
pub const BIND: &str = "127.0.0.1:8080";
pub const SETUP_FILE: &str = "operator-setup.token";

impl Platform {
    pub fn native() -> Result<Self> {
        if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Ok(Self::MacOs)
        } else {
            Err(Error::Unsupported)
        }
    }

    pub const fn layout(self) -> Layout {
        match self {
            Self::Linux => Layout {
                platform: self,
                account: "canaveral-core",
                binary: "/usr/lib/canaveral-core/canaverald",
                definition: "/etc/systemd/system/canaveral-core.service",
                service: UNIT,
                state: "/var/lib/canaveral-core",
                runtime: "/run/canaveral-core",
                logs: None,
                config: "/etc/canaveral-core/config.json",
                manifest: "/var/lib/.canaveral-core-install.json",
                assets: "/var/lib/.canaveral-core-install-assets",
            },
            Self::MacOs => Layout {
                platform: self,
                account: "_canaveral_core",
                binary: "/Library/Application Support/Canaveral Core/canaverald",
                definition: "/Library/LaunchDaemons/com.canaveral.core.plist",
                service: LABEL,
                state: "/Library/Application Support/Canaveral Core/state",
                runtime: "/Library/Application Support/Canaveral Core/runtime",
                logs: Some("/Library/Application Support/Canaveral Core/logs"),
                config: "/Library/Application Support/Canaveral Core/config.json",
                manifest: "/Library/Application Support/.canaveral-core-install.json",
                assets: "/Library/Application Support/.canaveral-core-install-assets",
            },
        }
    }
}

impl Layout {
    pub(crate) fn supervisor(self) -> Self {
        Self {
            account: "canaveral-supervisor",
            binary: "/usr/lib/canaveral-core/canaveral-supervisor",
            definition: "/etc/systemd/system/canaveral-supervisor.service",
            service: SUPERVISOR_UNIT,
            state: "/var/lib/canaveral-supervisor",
            runtime: "/run/canaveral-supervisor",
            ..self
        }
    }

    pub(crate) fn enablement(self) -> &'static str {
        if self.service == SUPERVISOR_UNIT {
            SUPERVISOR_ENABLED
        } else {
            ENABLED
        }
    }

    pub(crate) fn supervisor_definition(self) -> String {
        format!(
            "[Unit]\nDescription=Canaveral VM supervisor\nWants=dbus.socket\nAfter=dbus.socket\nBefore={UNIT}\n\n\
             [Service]\nType=notify\nUser={}\nNotifyAccess=main\n\
             ExecStart=+{} --vm-supervisor-service\nExecStopPost=+{} --vm-supervisor-fence\n\
             Restart=on-failure\nRestartSec=1s\nTimeoutStartSec=15s\nSlice=system.slice\nKillMode=control-group\nDelegate=no\n\
             UMask=0077\nLimitCORE=0\nStateDirectory=canaveral-supervisor\nStateDirectoryMode=0700\n\
             RuntimeDirectory=canaveral-supervisor\nRuntimeDirectoryMode=0711\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            self.account, self.binary, self.binary,
        )
    }

    pub(crate) fn serve_args(self, default_network: bool) -> Vec<&'static str> {
        let mut args = vec![self.binary, "serve", "--system", "--config", self.config];
        if default_network {
            args.extend(["--bind", BIND]);
        }
        args.extend(["--state-dir", self.state, "--runtime-dir", self.runtime]);
        if default_network {
            args.extend(["--origin", "http://127.0.0.1:8080"]);
        }
        args
    }

    #[cfg(test)]
    pub(crate) fn definition(self, default_network: bool) -> String {
        self.definition_with(default_network, false)
    }

    /// The exact service definition. A lab deployment that opts into Raft
    /// message cuts adds one fixed environment line to the Linux unit.
    pub(crate) fn definition_with(self, default_network: bool, lab_raft_cuts: bool) -> String {
        match self.platform {
            Platform::Linux => {
                let network = if default_network {
                    "After=network.target"
                } else {
                    "Wants=network-online.target\nAfter=network-online.target"
                };
                let lab = if lab_raft_cuts {
                    "Environment=CANAVERAL_LAB_RAFT_CUTS=1\n"
                } else {
                    ""
                };
                format!(
                "[Unit]\nDescription=Canaveral Core\n{network}\n\n\
                 [Service]\nType=exec\nUser={}\n{lab}ExecStart={}\nRestart=on-failure\nRestartSec=2s\n\
                 UMask=0077\nStateDirectory=canaveral-core\nStateDirectoryMode=0700\n\
                 RuntimeDirectory=canaveral-core\nRuntimeDirectoryMode=0700\n\
                 NoNewPrivileges=yes\nProtectSystem=strict\nProtectHome=yes\nPrivateTmp=yes\n\
                 PrivateDevices=yes\nProtectKernelTunables=yes\nProtectKernelModules=yes\n\
                 ProtectControlGroups=yes\nRestrictSUIDSGID=yes\nRestrictNamespaces=yes\nLimitCORE=0\n\
                 RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6\n\
                 CapabilityBoundingSet=\nAmbientCapabilities=\n\n\
                 [Install]\nWantedBy=multi-user.target\n",
                self.account,
                self.serve_args(default_network).join(" "),
                )
            }
            Platform::MacOs => {
                let args: String = self
                    .serve_args(default_network)
                    .iter()
                    .map(|arg| format!("        <string>{arg}</string>\n"))
                    .collect();
                let logs = self.logs.expect("macOS log directory");
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <plist version=\"1.0\">\n<dict>\n\
                     \x20   <key>Label</key><string>{LABEL}</string>\n\
                     \x20   <key>ProgramArguments</key>\n\
                     \x20   <array>\n{args}\x20   </array>\n\
                     \x20   <key>UserName</key><string>{}</string>\n\
                     \x20   <key>Umask</key><integer>63</integer>\n\
                     \x20   <key>StandardOutPath</key><string>{logs}/stdout.log</string>\n\
                     \x20   <key>StandardErrorPath</key><string>{logs}/stderr.log</string>\n\
                     \x20   <key>RunAtLoad</key><true/>\n\
                     \x20   <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
                     \x20   <key>AbandonProcessGroup</key><false/>\n\
                     \x20   <key>HardResourceLimits</key><dict><key>Core</key><integer>0</integer></dict>\n\
                     </dict>\n</plist>\n",
                    self.account,
                )
            }
        }
    }
}
