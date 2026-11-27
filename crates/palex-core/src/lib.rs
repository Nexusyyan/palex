//! Platform-agnostic launcher indexing, ranking, and bounded cache primitives.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultCategory {
    App,
    Command,
    Clipboard,
    Calculator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteEntry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: ResultCategory,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_entry_constructs() {
        let entry = PaletteEntry {
            id: "cmd:settings".to_string(),
            title: "Open Settings".to_string(),
            subtitle: "Palex preferences".to_string(),
            category: ResultCategory::Command,
        };
        assert_eq!(entry.category, ResultCategory::Command);
    }
}
