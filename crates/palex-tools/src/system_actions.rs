//! Cross-platform OS system actions provider (Lock Screen, Sleep, Empty Trash /
//! Recycle Bin with destructive guard, Toggle OS Appearance, Copy Local LAN IP,
//! Restart Finder / Explorer).

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use palex_core::fuzzy_score_text;
use palex_plugin_api::{
    ConfirmationPrompt, ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction,
    PaletteBadge, PastelTone, PluginError, ProviderCategory, ProviderHealth, ProviderManifest,
    ProviderResultItem, QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde_json::json;

/// Canonical provider ID for [`SystemActionsProvider`].
pub const SYSTEM_ACTIONS_PROVIDER_ID: &str = "builtin.system";

pub const ACTION_LOCK_SCREEN: &str = "sys.lock_screen";
pub const ACTION_SLEEP: &str = "sys.sleep";
pub const ACTION_EMPTY_TRASH: &str = "sys.empty_trash";
pub const ACTION_TOGGLE_APPEARANCE: &str = "sys.toggle_appearance";
pub const ACTION_COPY_LAN_IP: &str = "sys.copy_lan_ip";
pub const ACTION_RESTART_SHELL_UI: &str = "sys.restart_shell_ui";

/// Detects the primary non-loopback local IPv4 address using a zero-packet UDP
/// routing-table lookup (`connect("8.8.8.8:80")` + `local_addr()`).
pub fn detect_local_lan_ip() -> Option<Ipv4Addr> {
    for target in ["8.8.8.8:80", "1.1.1.1:80"] {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        if let Ok(local) = socket.local_addr()
            && let IpAddr::V4(ip) = local.ip()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            return Some(ip);
        }
    }
    None
}

/// Injectable OS executor trait enabling safe, deterministic unit tests without
/// triggering real screen locks, sleep, or trash deletion on the test host.
pub trait SystemActionRunner: Send + Sync {
    fn lock_screen(&self) -> Result<(), String>;
    fn sleep(&self) -> Result<(), String>;
    fn empty_trash(&self) -> Result<(), String>;
    fn toggle_appearance(&self) -> Result<(), String>;
    fn restart_shell_ui(&self) -> Result<(), String>;
    fn local_lan_ip(&self) -> Option<Ipv4Addr> {
        detect_local_lan_ip()
    }
}

/// Default production OS executor using macOS CLI / AppleScript, pure Win32
/// (`windows-sys`), and Linux freedesktop fallbacks.
#[derive(Debug, Default)]
pub struct OsSystemActionRunner;

impl SystemActionRunner for OsSystemActionRunner {
    fn lock_screen(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            run_os_cmd("pmset", &["displaysleepnow"])
        }
        #[cfg(target_os = "windows")]
        {
            // SAFETY: LockWorkStation takes no arguments and returns BOOL (non-zero on success).
            let ok = unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() };
            if ok != 0 {
                Ok(())
            } else {
                Err("LockWorkStation failed".to_string())
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            run_os_cmd("loginctl", &["lock-session"])
                .or_else(|_| run_os_cmd("xdg-screensaver", &["lock"]))
        }
    }

    fn sleep(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            run_os_cmd("pmset", &["sleepnow"])
        }
        #[cfg(target_os = "windows")]
        {
            // SAFETY: SetSuspendState(bHibernate=0, bForce=0, bWakeupEventsDisabled=0) puts system to sleep.
            let ok = unsafe { windows_sys::Win32::System::Power::SetSuspendState(0, 0, 0) };
            if ok != 0 {
                Ok(())
            } else {
                Err("SetSuspendState failed".to_string())
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            run_os_cmd("systemctl", &["suspend"])
        }
    }

    fn empty_trash(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            run_os_cmd("osascript", &["-e", "tell application \"Finder\" to empty trash"])
        }
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::Shell::{
                SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
            };
            let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
            // SAFETY: Null hwnd & null root path empties Recycle Bin on all drives.
            let hr = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), flags) };
            // S_OK (0) or E_UNEXPECTED (0x8000FFFF, returned by Windows when bin is already empty).
            if hr >= 0 || hr == -2147418113i32 {
                Ok(())
            } else {
                Err(format!("SHEmptyRecycleBinW failed with HRESULT 0x{hr:08X}"))
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            run_os_cmd("gio", &["trash", "--empty"])
        }
    }

    fn toggle_appearance(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            run_os_cmd(
                "osascript",
                &[
                    "-e",
                    "tell app \"System Events\" to tell appearance preferences to set dark mode to not dark mode",
                ],
            )
        }
        #[cfg(target_os = "windows")]
        {
            let script = "$p='HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize'; \
                $cur=(Get-ItemProperty -Path $p -Name AppsUseLightTheme -ErrorAction SilentlyContinue).AppsUseLightTheme; \
                $next=if($cur -eq 0){1}else{0}; \
                Set-ItemProperty -Path $p -Name AppsUseLightTheme -Value $next -Type DWord; \
                Set-ItemProperty -Path $p -Name SystemUsesLightTheme -Value $next -Type DWord";
            run_os_cmd(
                "powershell.exe",
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-InputFormat",
                    "None",
                    "-OutputFormat",
                    "Text",
                    "-Command",
                    script,
                ],
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Err("toggle OS appearance is not supported on this platform".to_string())
        }
    }

    fn restart_shell_ui(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            run_os_cmd("killall", &["Finder"])
        }
        #[cfg(target_os = "windows")]
        {
            let _ = run_os_cmd("taskkill", &["/F", "/IM", "explorer.exe"]);
            std::process::Command::new("explorer.exe")
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("failed to restart explorer.exe: {e}"))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Err("restart desktop file manager is not supported on this platform".to_string())
        }
    }
}

fn run_os_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("failed to launch `{program}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{program}` exited with status {status}"))
    }
}

struct SystemActionSpec {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    keywords: &'static [&'static str],
    icon: &'static str,
    tone: PastelTone,
    risk: RiskLevel,
}

fn platform_actions() -> Vec<SystemActionSpec> {
    let (trash_title, restart_title, restart_subtitle) = if cfg!(target_os = "windows") {
        (
            "Empty Recycle Bin",
            "Restart Explorer",
            "Restart Windows Explorer taskbar and desktop shell",
        )
    } else {
        (
            "Empty Trash",
            "Restart Finder",
            "Restart macOS Finder windows and desktop shell",
        )
    };

    vec![
        SystemActionSpec {
            id: ACTION_LOCK_SCREEN,
            title: "Lock Screen",
            subtitle: "Lock the desktop session immediately",
            keywords: &[
                "lock",
                "lock screen",
                "screen",
                "security",
                "\u{9501}\u{5C4F}",
                "\u{9501}\u{5B9A}\u{5C4F}\u{5E55}",
            ],
            icon: "lock",
            tone: PastelTone::Sand,
            risk: RiskLevel::Normal,
        },
        SystemActionSpec {
            id: ACTION_SLEEP,
            title: "Sleep",
            subtitle: "Put this computer to sleep",
            keywords: &[
                "sleep",
                "suspend",
                "standby",
                "power",
                "\u{7761}\u{7720}",
                "\u{4F11}\u{7720}",
            ],
            icon: "moon",
            tone: PastelTone::Lilac,
            risk: RiskLevel::Caution,
        },
        SystemActionSpec {
            id: ACTION_EMPTY_TRASH,
            title: trash_title,
            subtitle: "Permanently delete items in Trash / Recycle Bin (requires confirmation)",
            keywords: &[
                "empty",
                "trash",
                "recycle",
                "bin",
                "garbage",
                "clean",
                "\u{6E05}\u{7A7A}\u{5E9F}\u{7EB8}\u{7BD3}",
                "\u{6E05}\u{7A7A}\u{56DE}\u{6536}\u{7AD9}",
            ],
            icon: "trash",
            tone: PastelTone::Rose,
            risk: RiskLevel::Destructive,
        },
        SystemActionSpec {
            id: ACTION_TOGGLE_APPEARANCE,
            title: "Toggle OS Appearance",
            subtitle: "Switch operating system Light and Dark mode",
            keywords: &[
                "dark",
                "light",
                "appearance",
                "theme",
                "os theme",
                "mode",
                "\u{7CFB}\u{7EDF}\u{5916}\u{89C2}",
                "\u{6DF1}\u{8272}\u{6A21}\u{5F0F}",
            ],
            icon: "contrast",
            tone: PastelTone::Butter,
            risk: RiskLevel::Normal,
        },
        SystemActionSpec {
            id: ACTION_COPY_LAN_IP,
            title: "Copy Local LAN IP",
            subtitle: "Copy this device's primary non-loopback IPv4 address",
            keywords: &[
                "ip",
                "lan",
                "local ip",
                "ipv4",
                "network",
                "address",
                "\u{5C40}\u{57DF}\u{7F51}",
                "\u{672C}\u{673A}IP",
            ],
            icon: "network",
            tone: PastelTone::Teal,
            risk: RiskLevel::Normal,
        },
        SystemActionSpec {
            id: ACTION_RESTART_SHELL_UI,
            title: restart_title,
            subtitle: restart_subtitle,
            keywords: &[
                "restart",
                "finder",
                "explorer",
                "shell",
                "file manager",
                "\u{91CD}\u{542F}\u{8BBF}\u{8FBE}",
                "\u{91CD}\u{542F}\u{8D44}\u{6E90}\u{7BA1}\u{7406}\u{5668}",
            ],
            icon: "refresh",
            tone: PastelTone::Peach,
            risk: RiskLevel::Caution,
        },
    ]
}

/// Tier 1 OS System Actions provider (`Ambient { min_len: 1 }`).
pub struct SystemActionsProvider {
    manifest: ProviderManifest,
    enabled: AtomicBool,
    runner: Arc<dyn SystemActionRunner>,
}

impl SystemActionsProvider {
    /// Creates a new `SystemActionsProvider` backed by the default OS runner.
    pub fn new(enabled: bool) -> Self {
        Self::with_runner(enabled, Arc::new(OsSystemActionRunner))
    }

    /// Creates a new `SystemActionsProvider` with a custom [`SystemActionRunner`].
    pub fn with_runner(enabled: bool, runner: Arc<dyn SystemActionRunner>) -> Self {
        Self {
            manifest: ProviderManifest {
                id: SYSTEM_ACTIONS_PROVIDER_ID.to_string(),
                name: "System Actions".to_string(),
                description:
                    "Lock screen, sleep, empty trash, toggle OS appearance, copy LAN IP, and restart Finder/Explorer."
                        .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers: vec![TriggerRule::Ambient { min_len: 1 }],
                policy: QueryPolicy::Instant,
                timeout_ms: 150,
                permissions: vec!["system".to_string()],
                settings_schema: Vec::new(),
            },
            enabled: AtomicBool::new(enabled),
            runner,
        }
    }

    /// Enables or disables this provider at runtime.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    /// Returns whether this provider is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }
}

impl Default for SystemActionsProvider {
    fn default() -> Self {
        Self::new(true)
    }
}

#[async_trait]
impl SearchProvider for SystemActionsProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }

        let query = ctx.raw_query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        for spec in platform_actions() {
            let title_match = fuzzy_score_text(query, spec.title);
            let best_kw = spec
                .keywords
                .iter()
                .filter_map(|kw| fuzzy_score_text(query, kw).map(|(s, _)| s))
                .max();

            let (raw_score, match_indices) = match (title_match, best_kw) {
                (Some((ts, idx)), Some(ks)) => {
                    if ts >= ks {
                        (ts, idx)
                    } else {
                        (ks, Vec::new())
                    }
                }
                (Some((ts, idx)), None) => (ts, idx),
                (None, Some(ks)) => (ks, Vec::new()),
                (None, None) => continue,
            };

            let boost = host.frecency_boost(spec.id);
            let score = (raw_score * 80 / 100).saturating_add(boost);

            let subtitle = if spec.id == ACTION_COPY_LAN_IP {
                match self.runner.local_lan_ip() {
                    Some(ip) => format!("Copy {ip} to clipboard"),
                    None => spec.subtitle.to_string(),
                }
            } else {
                spec.subtitle.to_string()
            };

            let badge_label = match spec.risk {
                RiskLevel::Destructive => "Destructive",
                RiskLevel::Caution => "Caution",
                RiskLevel::Normal => "System",
            };

            results.push(ProviderResultItem {
                id: spec.id.to_string(),
                provider_id: SYSTEM_ACTIONS_PROVIDER_ID.to_string(),
                title: spec.title.to_string(),
                subtitle,
                category: ProviderCategory::Command,
                badge: Some(PaletteBadge {
                    label: badge_label.to_string(),
                    tone: spec.tone,
                }),
                score,
                match_indices,
                icon: Some(IconRef::Builtin {
                    name: spec.icon.to_string(),
                    tone: Some(spec.tone),
                }),
                actions: vec![PaletteAction {
                    id: "run".to_string(),
                    label: spec.title.to_string(),
                    shortcut_hint: Some("Enter".to_string()),
                    is_default: true,
                    risk: spec.risk,
                }],
                preview: None,
                payload: Some(json!({ "systemAction": spec.id })),
                highlight_card: false,
                risk: spec.risk,
            });
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        if ctx.limit > 0 && results.len() > ctx.limit {
            results.truncate(ctx.limit);
        }

        Ok(results)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let action = ctx
            .payload
            .get("systemAction")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::InvalidInput("missing systemAction payload".to_string()))?;

        match action {
            ACTION_LOCK_SCREEN => {
                self.runner.lock_screen().map_err(PluginError::Execution)?;
                host.record_frecency(ACTION_LOCK_SCREEN);
                Ok(HostEffect::HidePalette {
                    action: ACTION_LOCK_SCREEN.to_string(),
                    message: "Locked screen".to_string(),
                })
            }
            ACTION_SLEEP => {
                self.runner.sleep().map_err(PluginError::Execution)?;
                host.record_frecency(ACTION_SLEEP);
                Ok(HostEffect::HidePalette {
                    action: ACTION_SLEEP.to_string(),
                    message: "Putting system to sleep".to_string(),
                })
            }
            ACTION_EMPTY_TRASH => {
                if !ctx.confirmed {
                    return Ok(HostEffect::NeedsConfirmation {
                        prompt: ConfirmationPrompt {
                            prompt: "Permanently empty Trash / Recycle Bin? This action cannot be undone.".to_string(),
                            command_preview: None,
                        },
                    });
                }
                self.runner.empty_trash().map_err(PluginError::Execution)?;
                host.record_frecency(ACTION_EMPTY_TRASH);
                Ok(HostEffect::Toast {
                    action: ACTION_EMPTY_TRASH.to_string(),
                    message: "Trash emptied".to_string(),
                })
            }
            ACTION_TOGGLE_APPEARANCE => {
                self.runner
                    .toggle_appearance()
                    .map_err(PluginError::Execution)?;
                host.record_frecency(ACTION_TOGGLE_APPEARANCE);
                Ok(HostEffect::Toast {
                    action: ACTION_TOGGLE_APPEARANCE.to_string(),
                    message: "Toggled OS appearance".to_string(),
                })
            }
            ACTION_COPY_LAN_IP => {
                host.record_frecency(ACTION_COPY_LAN_IP);
                match self.runner.local_lan_ip() {
                    Some(ip) => {
                        let ip_str = ip.to_string();
                        Ok(HostEffect::CopyText {
                            text: ip_str.clone(),
                            record_history: true,
                            message: format!("Copied local LAN IP {ip_str}"),
                        })
                    }
                    None => Ok(HostEffect::Toast {
                        action: ACTION_COPY_LAN_IP.to_string(),
                        message: "No active non-loopback IPv4 interface detected".to_string(),
                    }),
                }
            }
            ACTION_RESTART_SHELL_UI => {
                self.runner
                    .restart_shell_ui()
                    .map_err(PluginError::Execution)?;
                host.record_frecency(ACTION_RESTART_SHELL_UI);
                Ok(HostEffect::Toast {
                    action: ACTION_RESTART_SHELL_UI.to_string(),
                    message: if cfg!(target_os = "windows") {
                        "Restarted Windows Explorer".to_string()
                    } else {
                        "Restarted Finder".to_string()
                    },
                })
            }
            other => Err(PluginError::InvalidInput(format!(
                "unknown system action `{other}`"
            ))),
        }
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        if !self.is_enabled() {
            return ProviderHealth::Disabled;
        }
        ProviderHealth::Ready {
            detail: Some("6 system actions ready".to_string()),
        }
    }
}
