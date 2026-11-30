use super::account::{AccountArgs, AccountRef};
use alloy_primitives::{BlockNumber, U256};
use clap::Parser;
use parking_lot::Mutex;
use reth_db_api::{
    cursor::{DbCursorRO, DbDupCursorRO},
    database::Database,
    tables,
    transaction::DbTx,
};
use reth_db_common::DbTool;
use reth_node_builder::NodeTypesWithDB;
use reth_primitives_traits::{Account, AccountKey, WordIndex};
use reth_provider::{
    providers::{BlockchainProvider, ProviderNodeTypes},
    StaticFileProviderFactory,
};
use reth_storage_api::{BlockNumReader, StateProviderFactory, StorageSettingsCache};
use reth_tasks::spawn_scoped_os_thread;
use std::{
    collections::BTreeSet,
    thread,
    time::{Duration, Instant},
};
use tracing::info;

/// Log progress every 30 seconds
const LOG_INTERVAL: Duration = Duration::from_secs(30);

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

/// An account's info, when its address is known, and its nonzero words.
type AccountState = (Option<Account>, Vec<(WordIndex, U256)>);

impl Command {
    /// Execute `db state` command
    pub fn execute<N: ProviderNodeTypes>(self, tool: &DbTool<N>) -> eyre::Result<()> {
        let account = self.account.account();
        let (info, words) = if let Some(block) = self.block {
            historical_state(tool, account, block, self.limit)?
        } else {
            current_state(tool, account, self.limit)?
        };
        self.print_results(account, self.block, info, &words);
        Ok(())
    }

    fn print_results(
        &self,
        account: AccountRef,
        block: Option<BlockNumber>,
        info: Option<Account>,
        words: &[(WordIndex, U256)],
    ) {
        match self.format {
            OutputFormat::Table => {
                println!("Account: {account}");
                if let Some(b) = block {
                    println!("Block: {b}");
                } else {
                    println!("Block: latest");
                }
                println!();

                if let Some(acc) = info {
                    println!("Nonce: {}", acc.nonce);
                    println!("Balance: {} wei", acc.balance);
                    if let Some(code_hash) = acc.bytecode_hash {
                        println!("Code hash: {code_hash}");
                    }
                } else if account.address().is_some() {
                    println!("Account not found");
                } else {
                    println!("Account info needs an address");
                }

                println!();
                println!("Storage ({} words):", words.len());
                println!("{:-<81}", "");
                println!("{:<12} | {:<66}", "Word", "Value");
                println!("{:-<81}", "");
                for (word, value) in words {
                    println!("{word:<12} | {value:#066x}");
                }
            }
            OutputFormat::Json => {
                let output = serde_json::json!({
                    "address": account.address().map(|a| a.to_string()),
                    "id": account.id(),
                    "block": block,
                    "account": info.map(|a| serde_json::json!({
                        "nonce": a.nonce,
                        "balance": a.balance.to_string(),
                        "code_hash": a.bytecode_hash.map(|h| h.to_string()),
                    })),
                    "storage": words.iter().map(|(word, v)| {
                        serde_json::json!({
                            "word": word,
                            "value": format!("{v:#066x}"),
                        })
                    }).collect::<Vec<_>>(),
                });
                println!("{}", serde_json::to_string_pretty(&output).unwrap());
            }
            OutputFormat::Csv => {
                println!("word,value");
                for (word, value) in words {
                    println!("{word},{value:#066x}");
                }
            }
        }
    }
}

/// Reads the account and its first `limit` nonzero words from the plain state tables.
fn current_state<N: NodeTypesWithDB>(
    tool: &DbTool<N>,
    account: AccountRef,
    limit: usize,
) -> eyre::Result<AccountState> {
    let id = account.id();
    tool.provider_factory.db_ref().view(|tx| {
        let info = account
            .address()
            .map(|a| tx.get::<tables::PlainAccountState>(a))
            .transpose()?
            .flatten();
        let mut cursor = tx.cursor_dup_read::<tables::PlainStorageState>()?;
        let mut words = Vec::new();
        let mut last_log = Instant::now();
        for (idx, entry) in cursor.walk_dup(Some(id), None)?.enumerate() {
            let (_, entry) = entry?;
            if !entry.value.is_zero() {
                words.push((entry.key, entry.value));
            }
            if words.len() >= limit {
                break;
            }
            if last_log.elapsed() >= LOG_INTERVAL {
                info!(target: "reth::cli", id, words_scanned = idx, "Scanning storage words");
                last_log = Instant::now();
            }
        }
        Ok::<_, eyre::Report>((info, words))
    })?
}

/// Reads the account and its first `limit` nonzero words as of `block`.
///
/// Words are enumerated from the storage changesets, not the current state.
fn historical_state<N: ProviderNodeTypes>(
    tool: &DbTool<N>,
    account: AccountRef,
    block: BlockNumber,
    limit: usize,
) -> eyre::Result<AccountState> {
    let id = account.id();
    let provider =
        BlockchainProvider::new(tool.provider_factory.clone())?.history_by_block_number(block)?;
    let info = account.address().map(|a| provider.basic_account(&a)).transpose()?.flatten();

    let mut word_keys = BTreeSet::new();
    if tool.provider_factory.cached_storage_settings().storage_v2 {
        collect_staticfile_storage_keys(tool, id, &mut word_keys)?;
    } else {
        collect_mdbx_storage_keys_parallel(tool, id, &mut word_keys)?;
    }
    info!(target: "reth::cli", id, block, total_keys = word_keys.len(), "Found words to query");

    let mut words = Vec::new();
    let mut last_log = Instant::now();
    for (idx, word) in word_keys.iter().enumerate() {
        if let Some(value) = provider.storage(id, *word)? &&
            !value.is_zero()
        {
            words.push((*word, value));
        }
        if words.len() >= limit {
            break;
        }
        if last_log.elapsed() >= LOG_INTERVAL {
            info!(
                target: "reth::cli",
                id,
                block,
                keys_total = word_keys.len(),
                words_scanned = idx,
                words_found = words.len(),
                "Scanning historical storage words"
            );
            last_log = Instant::now();
        }
    }
    Ok((info, words))
}

/// Collects storage keys from static file StorageChangeSets (storage_v2).
fn collect_staticfile_storage_keys<N: ProviderNodeTypes>(
    tool: &DbTool<N>,
    id: AccountKey,
    keys: &mut BTreeSet<WordIndex>,
) -> eyre::Result<()> {
    let tip = tool.provider_factory.provider()?.best_block_number()?;

    if tip == 0 {
        return Ok(());
    }

    info!(
        target: "reth::cli",
        id,
        tip,
        "Scanning static file storage changesets"
    );

    let static_file_provider = tool.provider_factory.static_file_provider();
    let walker = static_file_provider.walk_storage_changeset_range(0..=tip);

    let mut total_scanned = 0usize;
    let mut last_log = Instant::now();

    for changeset_result in walker {
        let (block_addr, storage_entry) = changeset_result?;
        total_scanned += 1;

        if block_addr.address() == id {
            keys.insert(storage_entry.key);
        }

        if last_log.elapsed() >= LOG_INTERVAL {
            info!(
                target: "reth::cli",
                id,
                entries_scanned = total_scanned,
                unique_keys = keys.len(),
                "Scanning static file storage changesets"
            );
            last_log = Instant::now();
        }
    }

    info!(
        target: "reth::cli",
        id,
        total_entries = total_scanned,
        unique_keys = keys.len(),
        "Finished static file storage changeset scan"
    );

    Ok(())
}

/// Collects storage keys from MDBX StorageChangeSets using parallel block range scanning.
fn collect_mdbx_storage_keys_parallel<N: ProviderNodeTypes>(
    tool: &DbTool<N>,
    id: AccountKey,
    keys: &mut BTreeSet<WordIndex>,
) -> eyre::Result<()> {
    const CHUNK_SIZE: u64 = 500_000; // 500k blocks per thread
    let num_threads =
        std::thread::available_parallelism().map(|p| p.get().saturating_sub(1).max(1)).unwrap_or(4);

    // Get the current tip block
    let tip = tool.provider_factory.provider()?.best_block_number()?;

    if tip == 0 {
        return Ok(());
    }

    info!(
        target: "reth::cli",
        id,
        tip,
        chunk_size = CHUNK_SIZE,
        num_threads,
        "Starting parallel MDBX changeset scan"
    );

    // Shared state for collecting keys
    let collected_keys: Mutex<BTreeSet<WordIndex>> = Mutex::new(BTreeSet::new());
    let total_entries_scanned = Mutex::new(0usize);

    // Create chunk ranges
    let mut chunks: Vec<(u64, u64)> = Vec::new();
    let mut start = 0u64;
    while start <= tip {
        let end = (start + CHUNK_SIZE - 1).min(tip);
        chunks.push((start, end));
        start = end + 1;
    }

    let chunks_ref = &chunks;
    let next_chunk = Mutex::new(0usize);
    let next_chunk_ref = &next_chunk;
    let collected_keys_ref = &collected_keys;
    let total_entries_ref = &total_entries_scanned;

    thread::scope(|s| {
        let handles: Vec<_> = (0..num_threads)
            .map(|thread_id| {
                spawn_scoped_os_thread(s, "db-state-worker", move || {
                    loop {
                        // Get next chunk to process
                        let chunk_idx = {
                            let mut idx = next_chunk_ref.lock();
                            if *idx >= chunks_ref.len() {
                                return Ok::<_, eyre::Report>(());
                            }
                            let current = *idx;
                            *idx += 1;
                            current
                        };

                        let (chunk_start, chunk_end) = chunks_ref[chunk_idx];

                        // Open a new read transaction for this chunk
                        tool.provider_factory.db_ref().view(|tx| {
                            tx.disable_long_read_transaction_safety();

                            let mut changeset_cursor =
                                tx.cursor_read::<tables::StorageChangeSets>()?;
                            let start_key =
                                reth_db_api::models::BlockNumberAddress((chunk_start, id));
                            let end_key = reth_db_api::models::BlockNumberAddress((chunk_end, id));

                            let mut local_keys = BTreeSet::<WordIndex>::new();
                            let mut entries_in_chunk = 0usize;

                            for entry in changeset_cursor.walk_range(start_key..=end_key)? {
                                let (block_addr, storage_entry) = entry?;
                                if block_addr.address() == id {
                                    local_keys.insert(storage_entry.key);
                                }
                                entries_in_chunk += 1;
                            }

                            // Merge into global state
                            collected_keys_ref.lock().extend(local_keys);
                            *total_entries_ref.lock() += entries_in_chunk;

                            info!(
                                target: "reth::cli",
                                thread_id,
                                chunk_start,
                                chunk_end,
                                entries_in_chunk,
                                "Thread completed chunk"
                            );

                            Ok::<_, eyre::Report>(())
                        })??;
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().map_err(|_| eyre::eyre!("Thread panicked"))??;
        }

        Ok::<_, eyre::Report>(())
    })?;

    let final_keys = collected_keys.into_inner();
    let total = *total_entries_scanned.lock();

    info!(
        target: "reth::cli",
        id,
        total_entries = total,
        unique_keys = final_keys.len(),
        "Finished parallel MDBX changeset scan"
    );

    keys.extend(final_keys);
    Ok(())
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
    use alloy_primitives::{address, Address};
    use reth_db_api::transaction::DbTxMut;
    use reth_primitives_traits::{account_key, StorageEntry};
    use reth_provider::{
        test_utils::{blocks::BlockchainTestData, create_test_provider_factory},
        BlockWriter, ExecutionOutcome, OriginalValuesKnown, StageCheckpointWriter,
        StateWriteConfig, StateWriter,
    };
    use reth_stages_types::{StageCheckpoint, StageId};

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

    #[test]
    fn address_and_id_read_the_same_words() {
        let address: alloy_primitives::Address = ADDRESS.parse().unwrap();
        let id = account_key(&address);
        let info = Account { nonce: 3, ..Default::default() };
        let tool = DbTool::new(create_test_provider_factory()).unwrap();
        tool.provider_factory
            .db_ref()
            .update(|tx| {
                tx.put::<tables::PlainAccountState>(address, info)?;
                for (word, value) in [(0, 1u64), (5, 0), (9, 2), (u32::MAX, 3)] {
                    let entry = StorageEntry { key: word, value: U256::from(value) };
                    tx.put::<tables::PlainStorageState>(id, entry)?;
                }
                tx.put::<tables::PlainStorageState>(
                    id.wrapping_add(1),
                    StorageEntry { key: 1, value: U256::from(9) },
                )
            })
            .unwrap()
            .unwrap();
        let expected = vec![(0, U256::from(1)), (9, U256::from(2)), (u32::MAX, U256::from(3))];

        let by_address = Command::try_parse_from(["state", ADDRESS]).unwrap();
        let (by_address_info, by_address_words) =
            current_state(&tool, by_address.account.account(), by_address.limit).unwrap();
        assert_eq!(by_address_info, Some(info));
        assert_eq!(by_address_words, expected);

        let by_id = Command::try_parse_from(["state", "--id", &format!("{id:#x}")]).unwrap();
        let (by_id_info, by_id_words) =
            current_state(&tool, by_id.account.account(), by_id.limit).unwrap();
        assert_eq!(by_id_info, None, "an id alone does not name the account's address");
        assert_eq!(by_id_words, expected);

        let limited = Command::try_parse_from(["state", ADDRESS, "--limit", "2"]).unwrap();
        let (_, words) = current_state(&tool, limited.account.account(), limited.limit).unwrap();
        assert_eq!(words, expected[..2]);
    }

    #[test]
    fn historical_words_by_address_and_id() {
        // Block 3 creates accounts 1..=20 with words 1..=100 set to the word index. Block 4
        // doubles the words of even accounts and clears those of odd ones. Block 5 of the test data
        // recreates odd accounts without storage reverts, so the chain stops at block 4.
        let data = BlockchainTestData::default();
        let tool = DbTool::new(create_test_provider_factory()).unwrap();
        let provider_rw = tool.provider_factory.provider_rw().unwrap();
        provider_rw.insert_block(&data.genesis.clone().try_recover().unwrap()).unwrap();
        provider_rw
            .write_state(
                &ExecutionOutcome { first_block: 0, receipts: vec![vec![]], ..Default::default() },
                OriginalValuesKnown::No,
                StateWriteConfig::default(),
            )
            .unwrap();
        for (block, outcome) in data.blocks.iter().take(4) {
            provider_rw
                .append_blocks_with_state(vec![block.clone()], outcome, Default::default())
                .unwrap();
        }
        provider_rw.save_stage_checkpoint(StageId::Finish, StageCheckpoint::new(4)).unwrap();
        provider_rw.commit().unwrap();

        let state = |args: &[&str]| {
            let cmd = Command::try_parse_from(
                ["state"].iter().chain(args).chain(&["--limit", "3"]).copied(),
            )
            .unwrap();
            historical_state(&tool, cmd.account.account(), cmd.block.unwrap(), cmd.limit).unwrap()
        };
        let words = |scale: u64| -> Vec<(WordIndex, U256)> {
            (1..=3).map(|w: WordIndex| (w, U256::from(w as u64 * scale))).collect()
        };
        let even = Address::with_last_byte(2).to_string();
        let odd = Address::with_last_byte(1).to_string();

        let (info, by_address) = state(&[&even, "--block", "3"]);
        assert_eq!(info, Some(Account { nonce: 1, balance: U256::from(2), ..Default::default() }));
        assert_eq!(by_address, words(1));
        assert_eq!(current_state(&tool, AccountRef::Id(2), 3).unwrap().1, words(2));
        let (info, by_id) = state(&["--id", "2", "--block", "3"]);
        assert_eq!(info, None, "an id alone does not name the account's address");
        assert_eq!(by_id, by_address);

        let (info, by_address) = state(&[&even, "--block", "4"]);
        assert_eq!(info, Some(Account { nonce: 1, balance: U256::from(4), ..Default::default() }));
        assert_eq!(by_address, words(2));
        assert_eq!(state(&["--id", "2", "--block", "4"]).1, words(2));

        assert_eq!(state(&[&odd, "--block", "3"]).1, words(1));
        assert_eq!(state(&["--id", "1", "--block", "4"]).1, vec![], "cleared words are skipped");
    }
}
