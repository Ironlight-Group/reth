//! Storage sharded key
use crate::{
    table::{Decode, Encode},
    DatabaseError,
};
use alloy_primitives::BlockNumber;
use derive_more::AsRef;
use reth_primitives_traits::{AccountKey, StorageKey, WordIndex};
use serde::{Deserialize, Serialize};

use super::{sharded_key::BLOCK_NUMBER_SIZE, ShardedKey};

/// Number of indices in one shard.
pub const NUM_OF_INDICES_IN_SHARD: usize = 2_000;

/// The size of [`StorageShardedKey`] encode bytes.
/// The fields are: account key, word index, and block number
const STORAGE_SHARD_KEY_BYTES_SIZE: usize = StorageKey::ENCODED_LEN + BLOCK_NUMBER_SIZE;

/// Stack-allocated encoded key for `StorageShardedKey`.
///
/// This avoids heap allocation in hot database paths. The key layout is:
/// - [`AccountKey`]
/// - [`WordIndex`]
/// - `BlockNumber` (big-endian)
pub type StorageShardedKeyEncoded = [u8; STORAGE_SHARD_KEY_BYTES_SIZE];

/// Sometimes data can be too big to be saved for a single key. This helps out by dividing the data
/// into different shards. Example:
///
/// `Address | StorageKey | 200` -> data is from block 0 to 200.
///
/// `Address | StorageKey | 300` -> data is from block 201 to 300.
#[derive(
    Debug, Default, Clone, Eq, Ord, PartialOrd, PartialEq, AsRef, Serialize, Deserialize, Hash,
)]
pub struct StorageShardedKey {
    /// Account that owns the storage.
    pub address: AccountKey,
    /// Word index with highest block number.
    #[as_ref]
    pub sharded_key: ShardedKey<WordIndex>,
}

impl StorageShardedKey {
    /// Creates a new `StorageShardedKey`.
    pub const fn new(
        address: AccountKey,
        storage_key: WordIndex,
        highest_block_number: BlockNumber,
    ) -> Self {
        Self { address, sharded_key: ShardedKey { key: storage_key, highest_block_number } }
    }

    /// Creates a new key with the highest block number set to maximum.
    /// This is useful when we want to search the last value for a given key.
    pub const fn last(address: AccountKey, storage_key: WordIndex) -> Self {
        Self {
            address,
            sharded_key: ShardedKey { key: storage_key, highest_block_number: u64::MAX },
        }
    }
}

impl Encode for StorageShardedKey {
    type Encoded = StorageShardedKeyEncoded;

    #[inline]
    fn encode(self) -> Self::Encoded {
        let mut buf = [0u8; STORAGE_SHARD_KEY_BYTES_SIZE];
        buf[..StorageKey::ENCODED_LEN]
            .copy_from_slice(&StorageKey::new(self.address, self.sharded_key.key).to_be_bytes());
        buf[StorageKey::ENCODED_LEN..]
            .copy_from_slice(&self.sharded_key.highest_block_number.to_be_bytes());
        buf
    }
}

impl Decode for StorageShardedKey {
    fn decode(value: &[u8]) -> Result<Self, DatabaseError> {
        if value.len() != STORAGE_SHARD_KEY_BYTES_SIZE {
            return Err(DatabaseError::Decode)
        }
        let highest_block_number = u64::from_be_bytes(
            value[StorageKey::ENCODED_LEN..].try_into().map_err(|_| DatabaseError::Decode)?,
        );
        let key = StorageKey::from_be_bytes(
            value[..StorageKey::ENCODED_LEN].try_into().map_err(|_| DatabaseError::Decode)?,
        );

        Ok(Self {
            address: key.account(),
            sharded_key: ShardedKey::new(key.word(), highest_block_number),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_sharded_key_encode_decode_roundtrip() {
        let addr: AccountKey = 0x0102_0304;
        let storage_key: WordIndex = 0x0506_0708;
        let block_num = 0x123456789ABCDEFu64;
        let key = StorageShardedKey::new(addr, storage_key, block_num);

        let encoded = key.encode();

        // Verify it's stack-allocated
        assert_eq!(encoded.len(), STORAGE_SHARD_KEY_BYTES_SIZE);
        assert_eq!(std::mem::size_of_val(&encoded), STORAGE_SHARD_KEY_BYTES_SIZE);
        assert_eq!(encoded[..StorageKey::ENCODED_LEN], [1, 2, 3, 4, 5, 6, 7, 8]);

        // Verify roundtrip (check against expected values since key was consumed)
        let decoded = StorageShardedKey::decode(&encoded).unwrap();
        assert_eq!(decoded.address, addr);
        assert_eq!(decoded.sharded_key.key, storage_key);
        assert_eq!(decoded.sharded_key.highest_block_number, 0x123456789ABCDEFu64);
    }

    #[test]
    fn storage_sharded_key_last_works() {
        let key = StorageShardedKey::last(0x0102_0304, 0x0506_0708);
        assert_eq!(key.sharded_key.highest_block_number, u64::MAX);

        let encoded = key.encode();
        let decoded = StorageShardedKey::decode(&encoded).unwrap();
        assert_eq!(decoded.sharded_key.highest_block_number, u64::MAX);
    }
}
