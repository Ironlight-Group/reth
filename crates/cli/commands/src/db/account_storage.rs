use super::account::{AccountArgs, AccountRef};
use clap::Parser;
use human_bytes::human_bytes;
use reth_codecs::Compact;
use reth_db_api::{cursor::DbDupCursorRO, database::Database, tables, transaction::DbTx};
use reth_db_common::DbTool;
use reth_node_builder::NodeTypesWithDB;
use reth_primitives_traits::AccountKey;
use std::time::{Duration, Instant};
use tracing::info;

/// Log progress every 5 seconds
const LOG_INTERVAL: Duration = Duration::from_secs(5);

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

/// The words an account holds in `PlainStorageState` and their encoded size.
#[derive(Debug, Default, PartialEq, Eq)]
struct StorageUsage {
    words: usize,
    bytes: usize,
}

fn storage_usage<N: NodeTypesWithDB>(
    tool: &DbTool<N>,
    account: AccountRef,
) -> eyre::Result<StorageUsage> {
    let id = account.id();
    tool.provider_factory.db_ref().view(|tx| {
        let mut cursor = tx.cursor_dup_read::<tables::PlainStorageState>()?;
        let mut usage = StorageUsage::default();
        let mut buf = Vec::new();
        let mut last_log = Instant::now();

        for entry in cursor.walk_dup(Some(id), None)? {
            let (_, entry) = entry?;
            usage.words += 1;
            buf.clear();
            // An entry encodes its word index uncompressed, then the compressed value.
            usage.bytes += entry.to_compact(&mut buf);

            if last_log.elapsed() >= LOG_INTERVAL {
                info!(target: "reth::cli", id, words = usage.words, word = entry.key, "Processing storage words");
                last_log = Instant::now();
            }
        }

        // The dupsort table stores the account id once.
        if usage.words > 0 {
            usage.bytes += size_of::<AccountKey>();
        }

        Ok::<_, eyre::Report>(usage)
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, U256};
    use reth_db_api::transaction::DbTxMut;
    use reth_primitives_traits::{account_key, StorageEntry};
    use reth_provider::test_utils::create_test_provider_factory;

    #[test]
    fn address_and_id_count_the_same_words() {
        let address = address!("0x00000000000000000000000000000000deadbeef");
        let id = account_key(&address);
        let tool = DbTool::new(create_test_provider_factory()).unwrap();
        tool.provider_factory
            .db_ref()
            .update(|tx| {
                for word in [0, 7, u32::MAX] {
                    let entry = StorageEntry { key: word, value: U256::from(word) + U256::from(1) };
                    tx.put::<tables::PlainStorageState>(id, entry)?;
                }
                tx.put::<tables::PlainStorageState>(
                    id + 1,
                    StorageEntry { key: 0, value: U256::from(1) },
                )
            })
            .unwrap()
            .unwrap();

        let by_address =
            Command::try_parse_from(["account-storage", &address.to_string()]).unwrap();
        let by_id = Command::try_parse_from(["account-storage", "--id", "0xdeadbeef"]).unwrap();
        let by_address = storage_usage(&tool, by_address.account.account()).unwrap();
        let by_id = storage_usage(&tool, by_id.account.account()).unwrap();

        assert_eq!(by_address.words, 3);
        assert!(by_address.bytes > 0);
        assert_eq!(by_address, by_id);

        let empty = storage_usage(&tool, AccountRef::Id(id + 2)).unwrap();
        assert_eq!(empty, StorageUsage::default());
    }
}
