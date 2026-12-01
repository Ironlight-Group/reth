use super::{account::AccountArgs, words::storage_usage};
use clap::Parser;
use human_bytes::human_bytes;
use reth_db_common::DbTool;
use reth_node_builder::NodeTypesWithDB;

/// The arguments for the `reth db account-storage` command
#[derive(Parser, Debug)]
pub struct Command {
    #[command(flatten)]
    account: AccountArgs,
}

impl Command {
    /// Execute `db account-storage` command
    pub fn execute<N: NodeTypesWithDB>(self, tool: &DbTool<N>) -> eyre::Result<()> {
        let account = self.account.account();
        let usage = storage_usage(tool, account)?;

        println!("Account: {account}");
        println!("Storage words: {}", usage.words);
        println!("Storage size: {} (estimated)", human_bytes(usage.bytes as f64));

        Ok(())
    }
}
