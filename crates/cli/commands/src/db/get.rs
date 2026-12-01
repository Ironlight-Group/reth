use super::account::{parse_u32, AccountRef};
use alloy_primitives::{hex, Address, BlockHash};
use clap::Parser;
use reth_db::{
    static_file::{
        AccountChangesetMask, ColumnSelectorOne, ColumnSelectorTwo, HeaderWithHashMask,
        ReceiptMask, TransactionMask, TransactionSenderMask,
    },
    RawDupSort,
};
use reth_db_api::{
    cursor::{DbCursorRO, DbDupCursorRO},
    database::Database,
    models::{storage_sharded_key::StorageShardedKey, BlockNumberAddress, ShardedKey},
    table::{Compress, Decompress, DupSort, Table},
    tables,
    transaction::DbTx,
    RawKey, RawTable, TableViewer,
};
use reth_db_common::DbTool;
use reth_node_api::{HeaderTy, ReceiptTy, TxTy};
use reth_node_builder::NodeTypesWithDB;
use reth_primitives_traits::{AccountKey, StorageEntry, ValueWithSubKey, WordIndex};
use reth_provider::{
    providers::ProviderNodeTypes, ChangeSetReader, RocksDBProviderFactory,
    StaticFileProviderFactory,
};
use reth_static_file_types::StaticFileSegment;
use reth_storage_api::StorageChangeSetReader;
use tracing::error;

/// The arguments for the `reth db get` command
#[derive(Parser, Debug)]
pub struct Command {
    #[command(subcommand)]
    subcommand: Subcommand,
}

#[derive(clap::Subcommand, Debug)]
enum Subcommand {
    /// Gets the content of a database table for the given key
    Mdbx {
        table: tables::Tables,

        /// The key to get content for
        #[arg(value_parser = maybe_json_value_parser)]
        key: String,

        /// The subkey to get content for
        #[arg(value_parser = maybe_json_value_parser)]
        subkey: Option<String>,

        /// Optional end key for range query (exclusive upper bound)
        #[arg(value_parser = maybe_json_value_parser)]
        end_key: Option<String>,

        /// Optional end subkey for range query (exclusive upper bound)
        #[arg(value_parser = maybe_json_value_parser)]
        end_subkey: Option<String>,

        /// Output bytes instead of human-readable decoded value
        #[arg(long)]
        raw: bool,
    },
    /// Gets the content of a static file segment for the given key
    StaticFile {
        segment: StaticFileSegment,

        /// The key to get content for
        #[arg(value_parser = maybe_json_value_parser)]
        key: String,

        /// The subkey to get content for, for example address in changeset.
        ///
        /// For storage-changesets this is a word index (decimal or 0x-prefixed hex).
        #[arg(value_parser = maybe_json_value_parser)]
        subkey: Option<String>,

        /// Storage-changesets account address. KEY is then a block number.
        #[arg(long, conflicts_with = "id")]
        address: Option<Address>,

        /// Storage-changesets raw account id (decimal or 0x-prefixed hex). KEY is then a block
        /// number.
        #[arg(long, value_parser = parse_u32)]
        id: Option<AccountKey>,

        /// Output bytes instead of human-readable decoded value
        #[arg(long)]
        raw: bool,
    },
    /// Gets the content of a RocksDB table for the given key
    ///
    /// For history tables (accounts-history, storages-history), you can pass a plain address
    /// instead of a full JSON ShardedKey. Use --block to query a specific block number
    /// (seeks to the shard containing that block), or --all-shards to list all shards for
    /// the address. For storages-history, --id names the account by raw id instead.
    ///
    /// Examples:
    ///   reth db get rocksdb accounts-history 0xdBBE3D8c2d2b22A2611c5A94A9a12C2fCD49Eb29
    ///   reth db get rocksdb accounts-history 0xdBBE...Eb29 --block 1000000
    ///   reth db get rocksdb accounts-history 0xdBBE...Eb29 --all-shards
    ///   reth db get rocksdb storages-history 0xdBBE...Eb29 --storage-key 3
    ///   reth db get rocksdb storages-history --id 0xff --storage-key 0x03
    Rocksdb {
        /// The RocksDB table
        #[arg(value_enum)]
        table: RocksDbTable,

        /// The key to get content for. For history tables, this can be a plain address.
        #[arg(value_parser = maybe_json_value_parser, required_unless_present = "id")]
        key: Option<String>,

        /// Storages-history raw account id (decimal or 0x-prefixed hex), in place of KEY.
        #[arg(long, value_parser = parse_u32, conflicts_with = "key")]
        id: Option<AccountKey>,

        /// Target block number for history tables. Seeks to the shard containing this block.
        /// Defaults to the latest shard if not specified.
        #[arg(long)]
        block: Option<u64>,

        /// Word index for storages-history lookups (decimal or 0x-prefixed hex). Defaults to 0.
        #[arg(long, value_parser = parse_u32)]
        storage_key: Option<WordIndex>,

        /// List all shards for the given key (history tables only).
        #[arg(long)]
        all_shards: bool,

        /// Output bytes instead of human-readable decoded value
        #[arg(long)]
        raw: bool,
    },
}

/// RocksDB tables that can be queried.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum RocksDbTable {
    /// Transaction hash to transaction number mapping
    TransactionHashNumbers,
    /// Account history indices
    AccountsHistory,
    /// Storage history indices
    StoragesHistory,
}

impl Command {
    /// Execute `db get` command
    pub fn execute<N: ProviderNodeTypes>(self, tool: &DbTool<N>) -> eyre::Result<()> {
        match self.subcommand {
            Subcommand::Mdbx { table, key, subkey, end_key, end_subkey, raw } => {
                table.view(&GetValueViewer { tool, key, subkey, end_key, end_subkey, raw })?
            }
            Subcommand::Rocksdb { table, key, id, block, storage_key, all_shards, raw } => {
                let history = HistoryArgs { block, storage_key, all_shards, raw };
                get_rocksdb(tool, table, key.as_deref(), id, history)?;
            }
            Subcommand::StaticFile { segment, key, subkey, address, id, raw } => {
                let account = AccountRef::new(address, id).map(AccountRef::id);
                if account.is_some() && segment != StaticFileSegment::StorageChangeSets {
                    eyre::bail!("--address and --id are only supported for storage-changesets");
                }
                if let StaticFileSegment::StorageChangeSets = segment {
                    let word = subkey.as_deref().map(parse_u32).transpose()?;
                    let (block, account) = match account {
                        Some(account) => (table_key::<tables::Headers>(&key)?, Some(account)),
                        None => {
                            let key = table_key::<tables::StorageChangeSets>(&key)?;
                            (key.block_number(), word.map(|_| key.address()))
                        }
                    };

                    let provider = tool.provider_factory.static_file_provider();
                    let rows = storage_changeset_rows(&provider, block, account, word)?;
                    if word.is_none() {
                        println!("{}", serde_json::to_string_pretty(&rows)?);
                    } else if let Some((_, entry)) = rows.first() {
                        println!("{}", serde_json::to_string_pretty(entry)?);
                    } else {
                        error!(target: "reth::cli", "No content for the given table key.");
                    }
                    return Ok(());
                }

                let (key, subkey, mask): (u64, _, _) = match segment {
                    StaticFileSegment::Headers => (
                        table_key::<tables::Headers>(&key)?,
                        None,
                        <HeaderWithHashMask<HeaderTy<N>>>::MASK,
                    ),
                    StaticFileSegment::Transactions => (
                        table_key::<tables::Transactions>(&key)?,
                        None,
                        <TransactionMask<TxTy<N>>>::MASK,
                    ),
                    StaticFileSegment::Receipts => (
                        table_key::<tables::Receipts>(&key)?,
                        None,
                        <ReceiptMask<ReceiptTy<N>>>::MASK,
                    ),
                    StaticFileSegment::TransactionSenders => (
                        table_key::<tables::TransactionSenders>(&key)?,
                        None,
                        TransactionSenderMask::MASK,
                    ),
                    StaticFileSegment::AccountChangeSets => {
                        let subkey = subkey
                            .as_deref()
                            .map(table_subkey::<tables::AccountChangeSets>)
                            .transpose()?;
                        (
                            table_key::<tables::AccountChangeSets>(&key)?,
                            subkey,
                            AccountChangesetMask::MASK,
                        )
                    }
                    StaticFileSegment::StorageChangeSets => {
                        unreachable!("storage changesets handled above");
                    }
                };

                // handle account changesets differently if a subkey is provided.
                if let StaticFileSegment::AccountChangeSets = segment {
                    let Some(subkey) = subkey else {
                        // get all changesets for the block
                        let changesets = tool
                            .provider_factory
                            .static_file_provider()
                            .account_block_changeset(key)?;

                        println!("{}", serde_json::to_string_pretty(&changesets)?);
                        return Ok(())
                    };

                    let account = tool
                        .provider_factory
                        .static_file_provider()
                        .get_account_before_block(key, subkey)?;

                    if let Some(account) = account {
                        println!("{}", serde_json::to_string_pretty(&account)?);
                    } else {
                        error!(target: "reth::cli", "No content for the given table key.");
                    }

                    return Ok(())
                }

                let content = tool.provider_factory.static_file_provider().find_static_file(
                    segment,
                    |provider| {
                        let mut cursor = provider.cursor()?;
                        cursor.get(key.into(), mask).map(|result| {
                            result.map(|vec| {
                                vec.iter().map(|slice| slice.to_vec()).collect::<Vec<_>>()
                            })
                        })
                    },
                )?;

                match content {
                    Some(content) => {
                        if raw {
                            println!("{}", hex::encode_prefixed(&content[0]));
                        } else {
                            match segment {
                                StaticFileSegment::Headers => {
                                    let header = HeaderTy::<N>::decompress(content[0].as_slice())?;
                                    let block_hash = BlockHash::decompress(content[1].as_slice())?;
                                    println!(
                                        "Header\n{}\n\nBlockHash\n{}",
                                        serde_json::to_string_pretty(&header)?,
                                        serde_json::to_string_pretty(&block_hash)?
                                    );
                                }
                                StaticFileSegment::Transactions => {
                                    let transaction = TxTy::<N>::decompress(content[0].as_slice())?;
                                    println!("{}", serde_json::to_string_pretty(&transaction)?);
                                }
                                StaticFileSegment::Receipts => {
                                    let receipt =
                                        ReceiptTy::<N>::decompress(content[0].as_slice())?;
                                    println!("{}", serde_json::to_string_pretty(&receipt)?);
                                }
                                StaticFileSegment::TransactionSenders => {
                                    let sender =
                                        <<tables::TransactionSenders as Table>::Value>::decompress(
                                            content[0].as_slice(),
                                        )?;
                                    println!("{}", serde_json::to_string_pretty(&sender)?);
                                }
                                StaticFileSegment::AccountChangeSets => {
                                    unreachable!("account changeset static files are special cased before this match")
                                }
                                StaticFileSegment::StorageChangeSets => {
                                    unreachable!("storage changeset static files are special cased before this match")
                                }
                            }
                        }
                    }
                    None => {
                        error!(target: "reth::cli", "No content for the given table key.");
                    }
                };
            }
        }

        Ok(())
    }
}

/// Returns the storage changeset rows of `block`, narrowed to `account` and then to `word` when
/// given. A `word` without an `account` is ignored.
fn storage_changeset_rows(
    provider: &impl StorageChangeSetReader,
    block: u64,
    account: Option<AccountKey>,
    word: Option<WordIndex>,
) -> eyre::Result<Vec<(BlockNumberAddress, StorageEntry)>> {
    if let (Some(account), Some(word)) = (account, word) {
        let entry = provider.get_storage_before_block(block, account, word)?;
        return Ok(entry.map(|entry| ((block, account).into(), entry)).into_iter().collect());
    }
    let mut rows = provider.storage_changeset(block)?;
    rows.retain(|(key, _)| account.is_none_or(|account| key.address() == account));
    Ok(rows)
}

/// The `reth db get rocksdb` options for history tables.
#[derive(Debug, Clone, Copy)]
struct HistoryArgs {
    block: Option<u64>,
    storage_key: Option<WordIndex>,
    all_shards: bool,
    raw: bool,
}

/// Gets a value from a RocksDB table by key.
fn get_rocksdb<N: ProviderNodeTypes>(
    tool: &DbTool<N>,
    table: RocksDbTable,
    key: Option<&str>,
    id: Option<AccountKey>,
    history: HistoryArgs,
) -> eyre::Result<()> {
    let rocksdb = tool.provider_factory.rocksdb_provider();
    let HistoryArgs { block, storage_key, all_shards, raw } = history;

    if let RocksDbTable::StoragesHistory = table {
        return get_rocksdb_storage_history(&rocksdb, key, id, history);
    }
    if id.is_some() {
        eyre::bail!("--id is only supported for storages-history");
    }
    let key = key.expect("clap requires KEY without --id");

    match table {
        RocksDbTable::TransactionHashNumbers => {
            if block.is_some() || all_shards || storage_key.is_some() {
                return Err(eyre::eyre!(
                    "--block, --all-shards, and --storage-key are only supported for history tables"
                ));
            }
            get_rocksdb_table::<tables::TransactionHashNumbers>(&rocksdb, key, raw)
        }
        RocksDbTable::AccountsHistory => {
            if storage_key.is_some() {
                return Err(eyre::eyre!("--storage-key is only supported for storages-history"));
            }
            get_rocksdb_account_history(&rocksdb, key, block, all_shards, raw)
        }
        RocksDbTable::StoragesHistory => unreachable!("handled above"),
    }
}

/// Try to parse a key string as a plain address, falling back to JSON `ShardedKey` parsing.
fn parse_address(key: &str) -> eyre::Result<Address> {
    // Strip surrounding quotes that `maybe_json_value_parser` may have added
    let stripped = key.trim_matches('"');
    stripped.parse::<Address>().map_err(|e| eyre::eyre!("failed to parse address: {e}"))
}

/// Returns true if the key is shaped like a hex address, so a parse failure is a typo rather than
/// a JSON key.
fn looks_like_address(key: &str) -> bool {
    key.trim_matches('"').starts_with("0x")
}

/// Gets account history from RocksDB with ergonomic key parsing.
///
/// Accepts a plain address and uses seek to find the relevant shard.
fn get_rocksdb_account_history(
    rocksdb: &reth_provider::providers::RocksDBProvider,
    key: &str,
    block: Option<u64>,
    all_shards: bool,
    raw: bool,
) -> eyre::Result<()> {
    // Try parsing as a plain address first, fall back to full JSON ShardedKey
    match parse_address(key) {
        Ok(address) => {
            let block_number = block.unwrap_or(u64::MAX);
            let seek_key = ShardedKey::new(address, block_number);

            if all_shards {
                // Iterate all shards: seek from (address, 0) until address changes
                let start = ShardedKey::new(address, 0);
                let iter = rocksdb.iter_from::<tables::AccountsHistory>(start)?;
                for result in iter {
                    let (k, v) = result?;
                    if k.key != address {
                        break;
                    }
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "highest_block_number": k.highest_block_number,
                            "value": v,
                        }))?
                    );
                }
            } else {
                // Seek to the first shard with highest_block_number >= target
                let mut iter = rocksdb.iter_from::<tables::AccountsHistory>(seek_key)?;
                match iter.next() {
                    Some(Ok((k, v))) if k.key == address => {
                        if raw {
                            let raw_val = rocksdb.get_raw::<tables::AccountsHistory>(k)?;
                            if let Some(bytes) = raw_val {
                                println!("{}", hex::encode_prefixed(&bytes));
                            }
                        } else {
                            println!("{}", serde_json::to_string_pretty(&v)?);
                        }
                    }
                    Some(Err(e)) => return Err(e.into()),
                    _ => {
                        error!(target: "reth::cli", "No content for the given table key.");
                    }
                }
            }
            Ok(())
        }
        Err(e) if looks_like_address(key) => Err(e),
        Err(_) => {
            // Fall back to full JSON key parsing (e.g.
            // `{"key":"0x...","highest_block_number":...}`)
            if all_shards || block.is_some() {
                return Err(eyre::eyre!(
                    "--block and --all-shards require a plain address, not a JSON key"
                ));
            }
            get_rocksdb_table::<tables::AccountsHistory>(rocksdb, key, raw)
        }
    }
}

/// Gets storage history from RocksDB with ergonomic key parsing.
///
/// Accepts a plain address or a raw account id, plus an optional `--storage-key` word index, and
/// uses seek.
fn get_rocksdb_storage_history(
    rocksdb: &reth_provider::providers::RocksDBProvider,
    key: Option<&str>,
    id: Option<AccountKey>,
    history: HistoryArgs,
) -> eyre::Result<()> {
    let HistoryArgs { block, storage_key, all_shards, raw } = history;
    let account = match (id, key) {
        (Some(id), _) => id,
        (None, Some(key)) => match parse_address(key) {
            Ok(address) => AccountRef::Address(address).id(),
            Err(e) if looks_like_address(key) => return Err(e),
            Err(_) => {
                if all_shards || block.is_some() || storage_key.is_some() {
                    return Err(eyre::eyre!(
                        "--block, --all-shards, and --storage-key require a plain address or --id, not a JSON key"
                    ));
                }
                return get_rocksdb_table::<tables::StoragesHistory>(rocksdb, key, raw);
            }
        },
        (None, None) => unreachable!("clap requires KEY or --id"),
    };

    let shards = storage_history_shards(
        rocksdb,
        account,
        storage_key.unwrap_or_default(),
        block,
        all_shards,
    )?;
    if shards.is_empty() {
        error!(target: "reth::cli", "No content for the given table key.");
    }
    for (k, v) in shards {
        if all_shards {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "highest_block_number": k.sharded_key.highest_block_number,
                    "value": v,
                }))?
            );
        } else if raw {
            if let Some(bytes) = rocksdb.get_raw::<tables::StoragesHistory>(k)? {
                println!("{}", hex::encode_prefixed(&bytes));
            }
        } else {
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
    }
    Ok(())
}

/// Returns the storages-history shards of one word: every shard with `all_shards`, else the shard
/// that holds `block` (the latest shard without one).
fn storage_history_shards(
    rocksdb: &reth_provider::providers::RocksDBProvider,
    account: AccountKey,
    word: WordIndex,
    block: Option<u64>,
    all_shards: bool,
) -> eyre::Result<Vec<(StorageShardedKey, <tables::StoragesHistory as Table>::Value)>> {
    let from = if all_shards { 0 } else { block.unwrap_or(u64::MAX) };
    let iter = rocksdb
        .iter_from::<tables::StoragesHistory>(StorageShardedKey::new(account, word, from))?;
    let mut shards = Vec::new();
    for result in iter {
        let (k, v) = result?;
        if k.address != account || k.sharded_key.key != word {
            break;
        }
        shards.push((k, v));
        if !all_shards {
            break;
        }
    }
    Ok(shards)
}

/// Gets a value from a specific RocksDB table by exact key and prints it.
fn get_rocksdb_table<T: Table>(
    rocksdb: &reth_provider::providers::RocksDBProvider,
    key_str: &str,
    raw: bool,
) -> eyre::Result<()> {
    let key = table_key::<T>(key_str)?;

    if raw {
        let content = rocksdb.get_raw::<T>(key)?;
        match content {
            Some(bytes) => println!("{}", hex::encode_prefixed(&bytes)),
            None => error!(target: "reth::cli", "No content for the given table key."),
        }
    } else {
        let content = rocksdb.get::<T>(key)?;
        match content {
            Some(value) => println!("{}", serde_json::to_string_pretty(&value)?),
            None => error!(target: "reth::cli", "No content for the given table key."),
        }
    }

    Ok(())
}

/// Get an instance of key for given table
pub(crate) fn table_key<T: Table>(key: &str) -> Result<T::Key, eyre::Error> {
    serde_json::from_str(key).map_err(|e| eyre::eyre!(e))
}

/// Get an instance of subkey for given dupsort table
fn table_subkey<T: DupSort>(subkey: &str) -> Result<T::SubKey, eyre::Error> {
    serde_json::from_str(subkey).map_err(|e| eyre::eyre!(e))
}

struct GetValueViewer<'a, N: NodeTypesWithDB> {
    tool: &'a DbTool<N>,
    key: String,
    subkey: Option<String>,
    end_key: Option<String>,
    end_subkey: Option<String>,
    raw: bool,
}

impl<N: ProviderNodeTypes> TableViewer<()> for GetValueViewer<'_, N> {
    type Error = eyre::Report;

    fn view<T: Table>(&self) -> Result<(), Self::Error> {
        let key = table_key::<T>(&self.key)?;

        // A non-dupsort table cannot have subkeys. The `subkey` arg becomes the `end_key`. First we
        // check that `end_key` and `end_subkey` weren't previously given, as that wouldn't be
        // valid.
        if self.end_key.is_some() || self.end_subkey.is_some() {
            return Err(eyre::eyre!("Only END_KEY can be given for non-DUPSORT tables"));
        }

        let end_key = self.subkey.clone();

        // Check if we're doing a range query
        if let Some(ref end_key_str) = end_key {
            let end_key = table_key::<T>(end_key_str)?;

            // Use walk_range to iterate over the range
            let tx = self.tool.provider_factory.db_ref().tx()?;
            let mut cursor = tx.cursor_read::<T>()?;
            for result in cursor.walk_range(key..end_key)? {
                let (k, v) = result?;
                print_json(&row_json::<T>(k, v, self.raw))?;
            }
            tx.commit()?;
        } else {
            // Single key lookup
            let content = if self.raw {
                self.tool
                    .get::<RawTable<T>>(RawKey::from(key))?
                    .map(|content| hex::encode_prefixed(content.raw_value()))
            } else {
                self.tool.get::<T>(key)?.as_ref().map(serde_json::to_string_pretty).transpose()?
            };

            print_content(content, "key");
        }

        Ok(())
    }

    fn view_dupsort<T: DupSort>(&self) -> Result<(), Self::Error>
    where
        T::Value: reth_primitives_traits::ValueWithSubKey<SubKey = T::SubKey>,
    {
        // get a key for given table
        let key = table_key::<T>(&self.key)?;

        // Check if we're doing a range query
        if let Some(ref end_key_str) = self.end_key {
            let end_key = table_key::<T>(end_key_str)?;
            let Some(start_subkey) = self.subkey.as_deref() else {
                eyre::bail!("a subkey is required when end_key is given");
            };
            let start_subkey = table_subkey::<T>(start_subkey)?;
            let end_subkey_parsed =
                self.end_subkey.as_deref().map(table_subkey::<T>).transpose()?;

            let tx = self.tool.provider_factory.db_ref().tx()?;
            let mut cursor = tx.cursor_dup_read::<T>()?;

            // Seek to the starting key. If there is actually a key at the starting key then
            // seek to the subkey within it.
            if let Some((decoded_key, _)) = cursor.seek(key.clone())? &&
                decoded_key == key
            {
                cursor.seek_by_key_subkey(key.clone(), start_subkey.clone())?;
            }

            // Get the current position to start iteration
            let mut current = cursor.current()?;

            while let Some((decoded_key, decoded_value)) = current {
                // Extract the subkey using the ValueWithSubKey trait
                let decoded_subkey = decoded_value.get_subkey();

                // Check if we've reached the end (exclusive)
                if (&decoded_key, Some(&decoded_subkey)) >= (&end_key, end_subkey_parsed.as_ref()) {
                    break;
                }

                // Output the entry with both key and subkey
                print_json(&row_json::<T>(decoded_key, decoded_value, self.raw))?;

                // Move to next entry
                current = cursor.next()?;
            }
            tx.commit()?;
        } else {
            // Single key/subkey lookup
            let Some(subkey) = self.subkey.as_deref() else {
                eyre::bail!("a subkey is required for dupsort tables");
            };
            let subkey = table_subkey::<T>(subkey)?;

            let content = if self.raw {
                self.tool
                    .get_dup::<RawDupSort<T>>(RawKey::from(key), RawKey::from(subkey))?
                    .map(|content| hex::encode_prefixed(content.raw_value()))
            } else {
                self.tool
                    .get_dup::<T>(key, subkey)?
                    .as_ref()
                    .map(serde_json::to_string_pretty)
                    .transpose()?
            };

            print_content(content, "subkey");
        }
        Ok(())
    }
}

/// Builds the JSON object printed for a key-value pair in a range query.
fn row_json<T: Table>(key: T::Key, value: T::Value, raw: bool) -> serde_json::Value {
    if raw {
        row_object(
            hex::encode_prefixed(RawKey::from(key).raw_key()).into(),
            hex::encode_prefixed(value.compress().as_ref()).into(),
        )
    } else {
        row_object(serde_json::to_value(&key).unwrap(), serde_json::to_value(&value).unwrap())
    }
}

fn row_object(key: serde_json::Value, value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "key": key, "val": value })
}

fn print_json(value: &serde_json::Value) -> eyre::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Prints the looked up content, or logs that nothing exists for the given `key` or `subkey`.
fn print_content(content: Option<String>, missing: &str) {
    match content {
        Some(content) => println!("{content}"),
        None => error!(target: "reth::cli", "No content for the given table {missing}."),
    }
}

/// Map the user input value to json
pub(crate) fn maybe_json_value_parser(value: &str) -> Result<String, eyre::Error> {
    if serde_json::from_str::<serde::de::IgnoredAny>(value).is_ok() {
        Ok(value.to_string())
    } else {
        serde_json::to_string(&value).map_err(|e| eyre::eyre!(e))
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use alloy_primitives::{address, b256, U256};
    use clap::{Args, Parser};
    use reth_db_api::{
        models::{storage_sharded_key::StorageShardedKey, ShardedKey, StorageBeforeTx},
        AccountsHistory, HashedAccounts, Headers, StageCheckpoints, StoragesHistory,
    };
    use reth_primitives_traits::account_key;
    use reth_provider::StaticFileWriter;

    /// A helper type to parse Args more easily
    #[derive(Parser)]
    struct CommandParser<T: Args> {
        #[command(flatten)]
        args: T,
    }

    #[test]
    fn parse_numeric_key_args() {
        assert_eq!(table_key::<Headers>("123").unwrap(), 123);
        assert_eq!(
            table_key::<HashedAccounts>(
                "\"0x0ac361fe774b78f8fc4e86c1916930d150865c3fc2e21dca2e58833557608bac\""
            )
            .unwrap(),
            b256!("0x0ac361fe774b78f8fc4e86c1916930d150865c3fc2e21dca2e58833557608bac")
        );
    }

    #[test]
    fn parse_string_key_args() {
        assert_eq!(
            table_key::<StageCheckpoints>("\"MerkleExecution\"").unwrap(),
            "MerkleExecution"
        );
    }

    #[test]
    fn parse_json_key_args() {
        assert_eq!(
            table_key::<StoragesHistory>(r#"{ "address": 4210744129, "sharded_key": { "key": 3, "highest_block_number": 18446744073709551615 } }"#).unwrap(),
            StorageShardedKey::new(0xfafadb41, 3, 18446744073709551615)
        );
    }

    #[test]
    fn parse_json_key_for_account_history() {
        assert_eq!(
            table_key::<AccountsHistory>(r#"{ "key": "0x4448e1273fd5a8bfdb9ed111e96889c960eee145", "highest_block_number": 18446744073709551615 }"#).unwrap(),
            ShardedKey::new(
                address!("0x4448e1273fd5a8bfdb9ed111e96889c960eee145"),
                18446744073709551615
            )
        );
    }

    #[test]
    fn storages_history_by_address_or_id() {
        let address = address!("0x00000000000000000000000000000000deadbeef");
        let id = account_key(&address);
        let factory = reth_provider::test_utils::create_test_provider_factory();
        let rocksdb = factory.rocksdb_provider();
        for (account, word, highest, blocks) in [
            (id, 7, 10, vec![1, 10]),
            (id, 7, u64::MAX, vec![20, 30]),
            (id, 8, u64::MAX, vec![2]),
            (id + 1, 7, u64::MAX, vec![3]),
        ] {
            let list = reth_db_api::models::IntegerList::new(blocks).unwrap();
            rocksdb
                .put::<StoragesHistory>(StorageShardedKey::new(account, word, highest), &list)
                .unwrap();
        }
        let shards = |args: &[&str]| {
            let cli = CommandParser::<Command>::try_parse_from(
                ["db-get", "rocksdb", "storages-history"].into_iter().chain(args.iter().copied()),
            )
            .unwrap();
            let Subcommand::Rocksdb { key, id, block, storage_key, all_shards, .. } =
                cli.args.subcommand
            else {
                panic!("rocksdb subcommand")
            };
            let account = id.unwrap_or_else(|| account_key(&parse_address(&key.unwrap()).unwrap()));
            storage_history_shards(
                &rocksdb,
                account,
                storage_key.unwrap_or_default(),
                block,
                all_shards,
            )
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k.sharded_key.highest_block_number, v.iter().collect::<Vec<_>>()))
            .collect::<Vec<_>>()
        };

        let latest = vec![(u64::MAX, vec![20, 30])];
        assert_eq!(shards(&[&address.to_string(), "--storage-key", "7"]), latest);
        assert_eq!(shards(&["--id", "3735928559", "--storage-key", "0x07"]), latest);
        assert_eq!(
            shards(&["--id", "0xdeadbeef", "--storage-key", "7", "--block", "5"]),
            vec![(10, vec![1, 10])]
        );
        assert_eq!(
            shards(&["--id", "0xdeadbeef", "--storage-key", "7", "--all-shards"]),
            vec![(10, vec![1, 10]), (u64::MAX, vec![20, 30])]
        );
        assert_eq!(shards(&["--id", "0xdeadbeef", "--storage-key", "9"]), vec![]);
    }

    #[test]
    fn rocksdb_key_or_id() {
        let parse = |args: &[&str]| {
            CommandParser::<Command>::try_parse_from(
                ["db-get", "rocksdb"].into_iter().chain(args.iter().copied()),
            )
        };
        assert!(parse(&["storages-history"]).is_err());
        assert!(parse(&[
            "storages-history",
            "0x00000000000000000000000000000000deadbeef",
            "--id",
            "1"
        ])
        .is_err());
        assert!(parse(&["storages-history", "--id", "1", "--storage-key", "0x1"]).is_ok());
    }

    #[test]
    fn storage_changesets_by_address_or_id() {
        let address = address!("0x00000000000000000000000000000000deadbeef");
        let id = account_key(&address);
        let factory = reth_provider::test_utils::create_test_provider_factory();
        let provider = factory.static_file_provider();
        let change =
            |address, key, value| StorageBeforeTx { address, key, value: U256::from(value) };
        {
            let mut writer = provider.latest_writer(StaticFileSegment::StorageChangeSets).unwrap();
            writer.append_storage_changeset(vec![change(id, 1, 1)], 0).unwrap();
            writer
                .append_storage_changeset(
                    vec![change(id, 7, 5), change(id, 8, 6), change(id + 1, 7, 9)],
                    1,
                )
                .unwrap();
            writer.commit().unwrap();
        }
        let rows = |args: &[&str]| {
            let cli = CommandParser::<Command>::try_parse_from(
                ["db-get", "static-file", "storage-change-sets"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap();
            let Subcommand::StaticFile { key, subkey, address, id, .. } = cli.args.subcommand
            else {
                panic!("static-file subcommand")
            };
            let block = table_key::<Headers>(&key).unwrap();
            let word = subkey.as_deref().map(parse_u32).transpose().unwrap();
            storage_changeset_rows(
                &provider,
                block,
                AccountRef::new(address, id).map(AccountRef::id),
                word,
            )
            .unwrap()
            .into_iter()
            .map(|(key, entry)| (key.address(), entry.key, entry.value.to::<u64>()))
            .collect::<Vec<_>>()
        };

        let one = vec![(id, 7, 5)];
        assert_eq!(rows(&["1", "7", "--address", &address.to_string()]), one);
        assert_eq!(rows(&["1", "0x07", "--id", "0xdeadbeef"]), one);
        let account = vec![(id, 7, 5), (id, 8, 6)];
        assert_eq!(rows(&["1", "--address", &address.to_string()]), account);
        assert_eq!(rows(&["1", "--id", "3735928559"]), account);
        assert_eq!(rows(&["1"]).len(), 3);
        assert_eq!(rows(&["0", "7", "--id", "0xdeadbeef"]), vec![]);
    }
}
