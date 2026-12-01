use super::{
    account::AccountArgs,
    words::{current_state, historical_state, print_state},
};
use alloy_primitives::BlockNumber;
use clap::Parser;
use reth_db_common::DbTool;
use reth_provider::providers::ProviderNodeTypes;

/// The arguments for the `reth db state` command
#[derive(Parser, Debug)]
pub struct Command {
    #[command(flatten)]
    account: AccountArgs,

    /// Block number to query state at (uses current state if not provided)
    #[arg(long, short)]
    block: Option<BlockNumber>,

    /// Maximum number of storage words to display
    #[arg(long, short, default_value = "100")]
    limit: usize,

    /// Output format (table, json, csv)
    #[arg(long, short, default_value = "table")]
    format: OutputFormat,
}

impl Command {
    /// Execute `db state` command
    pub fn execute<N: ProviderNodeTypes>(self, tool: &DbTool<N>) -> eyre::Result<()> {
        let account = self.account.account();
        let (info, words) = if let Some(block) = self.block {
            historical_state(tool, account, block, self.limit)?
        } else {
            current_state(tool, account, self.limit)?
        };
        print_state(&self.format, account, self.block, info, &words);
        Ok(())
    }
}

#[derive(Debug, Clone, Default, clap::ValueEnum)]
pub enum OutputFormat {
    #[default]
    Table,
    Json,
    Csv,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::account::AccountRef;
    use alloy_primitives::address;

    const ADDRESS: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";

    #[test]
    fn parse_state_args() {
        let cmd = Command::try_parse_from(["state", ADDRESS, "--block", "1000000"]).unwrap();
        assert_eq!(
            cmd.account.account(),
            AccountRef::Address(address!("0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045"))
        );
        assert_eq!(cmd.block, Some(1000000));
    }

    #[test]
    fn parse_state_args_no_block() {
        let cmd = Command::try_parse_from(["state", "--id", "255"]).unwrap();
        assert_eq!(cmd.account.account(), AccountRef::Id(255));
        assert_eq!(cmd.block, None);
    }
}
