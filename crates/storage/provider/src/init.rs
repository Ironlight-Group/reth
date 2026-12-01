use crate::{
    ChainSpecProvider, DBProvider, EitherWriter, HistoryWriter, NodePrimitivesProvider,
    ProviderResult, RocksDBProviderFactory, StorageSettingsCache,
};
use alloy_consensus::BlockHeader;
use alloy_genesis::GenesisAccount;
use alloy_primitives::{Address, B256, U256};
use reth_chainspec::EthChainSpec;
use reth_db::{
    models::{storage_sharded_key::StorageShardedKey, ShardedKey},
    transaction::DbTxMut,
    BlockNumberList,
};
use reth_primitives_traits::{AccountKey, StorageKey, WordIndex};
use reth_storage_errors::{db::DatabaseError, provider::ProviderError};
use tracing::trace;

/// The storage key of the genesis slot `key` of the account at `address`.
///
/// A genesis alloc names storage by address and 32-byte slot. The account is the one the
/// interpreter addresses, and the slot is the word index.
///
/// # Errors
/// When `key` is past the last storage word.
pub fn genesis_storage_key(
    address: &Address,
    key: &B256,
) -> ProviderResult<(AccountKey, WordIndex)> {
    let storage_key =
        StorageKey::from_slot(address, &U256::from_be_bytes(key.0)).map_err(|_| {
            ProviderError::Database(DatabaseError::Other(format!(
                "genesis storage key {key} of {address} is past the last storage word"
            )))
        })?;
    Ok((storage_key.account(), storage_key.word()))
}

/// Inserts history indices for genesis accounts and storage.
///
/// Writes to either MDBX or `RocksDB` based on storage settings configuration,
/// using [`EitherWriter`] to abstract over the storage backend.
pub fn insert_genesis_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)> + Clone,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + ChainSpecProvider
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    let genesis_block_number = provider.chain_spec().genesis_header().number();
    insert_history(provider, alloc, genesis_block_number)
}

/// Inserts account history indices for genesis accounts.
pub fn insert_genesis_account_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)>,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + ChainSpecProvider
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    let genesis_block_number = provider.chain_spec().genesis_header().number();
    insert_account_history(provider, alloc, genesis_block_number)
}

/// Inserts storage history indices for genesis accounts.
pub fn insert_genesis_storage_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)>,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + ChainSpecProvider
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    let genesis_block_number = provider.chain_spec().genesis_header().number();
    insert_storage_history(provider, alloc, genesis_block_number)
}

/// Inserts history indices for genesis accounts and storage.
///
/// Writes to either MDBX or `RocksDB` based on storage settings configuration,
/// using [`EitherWriter`] to abstract over the storage backend.
pub fn insert_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)> + Clone,
    block: u64,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    insert_account_history(provider, alloc.clone(), block)?;
    insert_storage_history(provider, alloc, block)?;
    Ok(())
}

/// Inserts account history indices at the given block.
pub fn insert_account_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)>,
    block: u64,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    provider.with_rocksdb_batch(|batch| {
        let mut writer = EitherWriter::new_accounts_history(provider, batch)?;
        let list = BlockNumberList::new([block]).expect("single block always fits");
        for (addr, _) in alloc {
            writer.upsert_account_history(ShardedKey::last(*addr), &list)?;
        }
        trace!(target: "reth::provider", "Inserted account history");
        Ok(((), writer.into_raw_rocksdb_batch()))
    })?;

    Ok(())
}

/// Inserts storage history indices at the given block.
pub fn insert_storage_history<'a, 'b, Provider>(
    provider: &Provider,
    alloc: impl Iterator<Item = (&'a Address, &'b GenesisAccount)>,
    block: u64,
) -> ProviderResult<()>
where
    Provider: DBProvider<Tx: DbTxMut>
        + HistoryWriter
        + StorageSettingsCache
        + RocksDBProviderFactory
        + NodePrimitivesProvider,
{
    provider.with_rocksdb_batch(|batch| {
        let mut writer = EitherWriter::new_storages_history(provider, batch)?;
        let list = BlockNumberList::new([block]).expect("single block always fits");
        for (addr, account) in alloc {
            if let Some(storage) = &account.storage {
                for key in storage.keys() {
                    let (account, word) = genesis_storage_key(addr, key)?;
                    writer.upsert_storage_history(StorageShardedKey::last(account, word), &list)?;
                }
            }
        }
        trace!(target: "reth::cli", "Inserted storage history");
        Ok(((), writer.into_raw_rocksdb_batch()))
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genesis_storage_key_keys_by_account_and_word() {
        let address = Address::with_last_byte(9);
        assert_eq!(genesis_storage_key(&address, &B256::with_last_byte(7)).unwrap(), (9, 7));
    }

    #[test]
    fn genesis_storage_key_refuses_slots_past_the_last_word() {
        let key = B256::from(U256::from(1u64 << 32));
        let expected =
            format!("genesis storage key {key} of {} is past the last storage word", Address::ZERO);
        assert!(matches!(
            genesis_storage_key(&Address::ZERO, &key),
            Err(ProviderError::Database(DatabaseError::Other(message))) if message == expected
        ));
    }
}
