//! Built-in command catalog matching the Phase 1 IPC contract.

use serde::{Deserialize, Serialize};

pub const CMD_SETTINGS: &str = "cmd:settings";
pub const CMD_REFRESH_APPS: &str = "cmd:refresh_apps";
pub const CMD_CLEAR_CLIPBOARD: &str = "cmd:clear_clipboard";
pub const CMD_TOGGLE_THEME: &str = "cmd:toggle_theme";
pub const CMD_CHECK_UPDATES: &str = "cmd:check_updates";
pub const CMD_SEND_FILES: &str = "cmd:send_files";
pub const CMD_QUIT: &str = "cmd:quit";

/// Static built-in palette command metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinCommand {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub keywords: Vec<String>,
}

/// Returns the canonical list of Phase 1 built-in Palex commands.
pub fn builtin_commands() -> Vec<BuiltinCommand> {
    vec![
        BuiltinCommand {
            id: CMD_SETTINGS.to_string(),
            title: "Open Settings".to_string(),
            subtitle: "Configure theme, language, hotkey, and privacy".to_string(),
            keywords: vec![
                "preferences".to_string(),
                "config".to_string(),
                "theme".to_string(),
                "language".to_string(),
                "\u{8BBE}\u{7F6E}".to_string(),
                "\u{504F}\u{597D}\u{8BBE}\u{7F6E}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_REFRESH_APPS.to_string(),
            title: "Refresh Application Index".to_string(),
            subtitle: "Rescan installed applications and icon cache".to_string(),
            keywords: vec![
                "reload".to_string(),
                "rescan".to_string(),
                "apps".to_string(),
                "\u{5237}\u{65B0}".to_string(),
                "\u{5237}\u{65B0}\u{5E94}\u{7528}".to_string(),
                "\u{91CD}\u{626B}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_CLEAR_CLIPBOARD.to_string(),
            title: "Clear Unpinned Clipboard History".to_string(),
            subtitle: "Remove all unpinned local clipboard entries".to_string(),
            keywords: vec![
                "wipe".to_string(),
                "reset".to_string(),
                "history".to_string(),
                "\u{6E05}\u{7A7A}\u{526A}\u{8D34}\u{677F}".to_string(),
                "\u{6E05}\u{9664}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_TOGGLE_THEME.to_string(),
            title: "Toggle Light / Dark Theme".to_string(),
            subtitle: "Switch between Warm Paper Light and Dark appearance".to_string(),
            keywords: vec![
                "appearance".to_string(),
                "dark".to_string(),
                "light".to_string(),
                "\u{5207}\u{6362}\u{4E3B}\u{9898}".to_string(),
                "\u{6DF1}\u{8272}".to_string(),
                "\u{6D45}\u{8272}".to_string(),
                "\u{6697}\u{9ED1}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_SEND_FILES.to_string(),
            title: "Quick File Transfer".to_string(),
            subtitle: "Send files to a paired device or view active transfers".to_string(),
            keywords: vec![
                "send".to_string(),
                "transfer".to_string(),
                "file".to_string(),
                "share".to_string(),
                "drop".to_string(),
                "\u{53D1}\u{9001}\u{6587}\u{4EF6}".to_string(),
                "\u{4F20}\u{6587}\u{4EF6}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_CHECK_UPDATES.to_string(),
            title: "Check for Updates".to_string(),
            subtitle: "Check GitHub Releases for a newer version of Palex".to_string(),
            keywords: vec![
                "update".to_string(),
                "upgrade".to_string(),
                "version".to_string(),
                "release".to_string(),
                "\u{68C0}\u{67E5}\u{66F4}\u{65B0}".to_string(),
                "\u{5347}\u{7EA7}".to_string(),
            ],
        },
        BuiltinCommand {
            id: CMD_QUIT.to_string(),
            title: "Quit Palex".to_string(),
            subtitle: "Exit Palex desktop launcher".to_string(),
            keywords: vec![
                "exit".to_string(),
                "close".to_string(),
                "\u{9000}\u{51FA}".to_string(),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_phase1_builtin_command_ids() {
        let cmds = builtin_commands();
        let ids: Vec<&str> = cmds.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                CMD_SETTINGS,
                CMD_REFRESH_APPS,
                CMD_CLEAR_CLIPBOARD,
                CMD_TOGGLE_THEME,
                CMD_SEND_FILES,
                CMD_CHECK_UPDATES,
                CMD_QUIT,
            ]
        );
    }
}
