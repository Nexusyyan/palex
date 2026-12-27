//! Consolidated integration test entry point for `palex`.

#[path = "integration/cli_contract.rs"]
mod cli_contract;
#[path = "integration/file_transfer_e2e.rs"]
mod file_transfer_e2e;
#[path = "integration/lan_p2p_e2e.rs"]
mod lan_p2p_e2e;
#[cfg(feature = "mcp")]
#[path = "integration/mcp_contract.rs"]
mod mcp_contract;
#[path = "integration/provider_hub_e2e.rs"]
mod provider_hub_e2e;
#[path = "integration/sync_e2e.rs"]
mod sync_e2e;
#[path = "integration/updater_e2e.rs"]
mod updater_e2e;
