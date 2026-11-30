//! Account related models and types.

use super::{sharded_key::BLOCK_NUMBER_SIZE, ACCOUNT_KEY_LEN, ACCOUNT_WORD_LEN, WORD_INDEX_LEN};
use crate::{
    impl_fixed_arbitrary,
    table::{Decode, Encode},
    DatabaseError,
};
use alloy_primitives::BlockNumber;
use reth_primitives_traits::{AccountKey, WordIndex};
use serde::{Deserialize, Serialize};
use std::ops::{Bound, Range, RangeBounds, RangeInclusive};

/// Encoded width of a [`BlockNumberAddress`].
const BLOCK_NUMBER_ADDRESS_LEN: usize = BLOCK_NUMBER_SIZE + ACCOUNT_KEY_LEN;

const _: () = assert!(
    size_of::<<AccountKey as Encode>::Encoded>() == ACCOUNT_KEY_LEN &&
        size_of::<<WordIndex as Encode>::Encoded>() == WORD_INDEX_LEN,
    "table key widths follow the storage key types"
);

/// [`BlockNumber`] concatenated with [`AccountKey`]. Keys the storage changesets.
///
/// Since it's used as a key, it isn't compressed when encoding it.
#[derive(
    Debug, Default, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd, Hash,
)]
pub struct BlockNumberAddress(pub (BlockNumber, AccountKey));

impl BlockNumberAddress {
    /// Create a new Range from `start` to `end`
    ///
    /// Note: End is inclusive
    pub fn range(range: RangeInclusive<BlockNumber>) -> Range<Self> {
        (*range.start(), AccountKey::ZERO).into()..(*range.end() + 1, AccountKey::ZERO).into()
    }

    /// Return the block number
    pub const fn block_number(&self) -> BlockNumber {
        self.0 .0
    }

    /// Return the account key
    pub const fn address(&self) -> AccountKey {
        self.0 .1
    }

    /// Consumes `Self` and returns [`BlockNumber`], [`AccountKey`]
    pub const fn take(self) -> (BlockNumber, AccountKey) {
        (self.0 .0, self.0 .1)
    }
}

impl From<(BlockNumber, AccountKey)> for BlockNumberAddress {
    fn from(tpl: (u64, AccountKey)) -> Self {
        Self(tpl)
    }
}

impl Encode for BlockNumberAddress {
    type Encoded = [u8; BLOCK_NUMBER_ADDRESS_LEN];

    fn encode(self) -> Self::Encoded {
        let block_number = self.0 .0;
        let address = self.0 .1;

        let mut buf = [0u8; BLOCK_NUMBER_ADDRESS_LEN];

        buf[..BLOCK_NUMBER_SIZE].copy_from_slice(&block_number.to_be_bytes());
        buf[BLOCK_NUMBER_SIZE..].copy_from_slice(&address.encode());
        buf
    }
}

impl Decode for BlockNumberAddress {
    fn decode(value: &[u8]) -> Result<Self, DatabaseError> {
        let num = u64::from_be_bytes(
            value[..BLOCK_NUMBER_SIZE].try_into().map_err(|_| DatabaseError::Decode)?,
        );
        let hash = AccountKey::decode(&value[BLOCK_NUMBER_SIZE..])?;
        Ok(Self((num, hash)))
    }
}

/// A [`RangeBounds`] over a range of [`BlockNumberAddress`]s. Used to conveniently convert from a
/// range of [`BlockNumber`]s.
#[derive(Debug)]
pub struct BlockNumberAddressRange {
    /// Starting bound of the range.
    pub start: Bound<BlockNumberAddress>,
    /// Ending bound of the range.
    pub end: Bound<BlockNumberAddress>,
}

impl RangeBounds<BlockNumberAddress> for BlockNumberAddressRange {
    fn start_bound(&self) -> Bound<&BlockNumberAddress> {
        self.start.as_ref()
    }

    fn end_bound(&self) -> Bound<&BlockNumberAddress> {
        self.end.as_ref()
    }
}

impl<R: RangeBounds<BlockNumber>> From<R> for BlockNumberAddressRange {
    fn from(r: R) -> Self {
        let start = match r.start_bound() {
            Bound::Included(n) => Bound::Included(BlockNumberAddress((*n, AccountKey::ZERO))),
            Bound::Excluded(n) => Bound::Included(BlockNumberAddress((n + 1, AccountKey::ZERO))),
            Bound::Unbounded => Bound::Unbounded,
        };

        let end = match r.end_bound() {
            Bound::Included(n) => Bound::Excluded(BlockNumberAddress((n + 1, AccountKey::ZERO))),
            Bound::Excluded(n) => Bound::Excluded(BlockNumberAddress((*n, AccountKey::ZERO))),
            Bound::Unbounded => Bound::Unbounded,
        };

        Self { start, end }
    }
}

/// [`AccountKey`] concatenated with [`WordIndex`]. Used by `reth_etl` and history stages.
///
/// Since it's used as a key, it isn't compressed when encoding it.
#[derive(
    Debug, Default, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd, Hash,
)]
pub struct AddressStorageKey(pub (AccountKey, WordIndex));

impl Encode for AddressStorageKey {
    type Encoded = [u8; ACCOUNT_WORD_LEN];

    fn encode(self) -> Self::Encoded {
        let address = self.0 .0;
        let storage_key = self.0 .1;

        let mut buf = [0u8; ACCOUNT_WORD_LEN];

        buf[..ACCOUNT_KEY_LEN].copy_from_slice(&address.encode());
        buf[ACCOUNT_KEY_LEN..].copy_from_slice(&storage_key.encode());
        buf
    }
}

impl Decode for AddressStorageKey {
    fn decode(value: &[u8]) -> Result<Self, DatabaseError> {
        let address = AccountKey::decode(&value[..ACCOUNT_KEY_LEN])?;
        let storage_key = WordIndex::decode(&value[ACCOUNT_KEY_LEN..])?;
        Ok(Self((address, storage_key)))
    }
}

impl_fixed_arbitrary!(
    (BlockNumberAddress, BLOCK_NUMBER_ADDRESS_LEN),
    (AddressStorageKey, ACCOUNT_WORD_LEN)
);

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::address;
    use rand::{rng, Rng};

    #[test]
    fn test_block_number_address() {
        let num = 1u64;
        let hash = address!("0xba5e000000000000000000000000000000000000");
        let key = BlockNumberAddress((num, hash));

        let mut bytes = [0u8; BLOCK_NUMBER_ADDRESS_LEN];
        bytes[..BLOCK_NUMBER_SIZE].copy_from_slice(&num.to_be_bytes());
        bytes[BLOCK_NUMBER_SIZE..].copy_from_slice(hash.as_slice());

        let encoded = Encode::encode(key);
        assert_eq!(encoded, bytes);

        let decoded: BlockNumberAddress = Decode::decode(&encoded).unwrap();
        assert_eq!(decoded, key);
    }

    #[test]
    fn test_block_number_address_rand() {
        let mut bytes = [0u8; BLOCK_NUMBER_ADDRESS_LEN];
        rng().fill(bytes.as_mut_slice());
        let key = BlockNumberAddress::arbitrary(&mut Unstructured::new(&bytes)).unwrap();
        assert_eq!(bytes, Encode::encode(key));
    }

    #[test]
    fn test_address_storage_key() {
        let storage_key = WordIndex::from_be_bytes(alloy_primitives::B256::random().0);
        let address = address!("0xba5e000000000000000000000000000000000000");
        let key = AddressStorageKey((address, storage_key));

        let mut bytes = [0u8; ACCOUNT_WORD_LEN];
        bytes[..ACCOUNT_KEY_LEN].copy_from_slice(address.as_slice());
        bytes[ACCOUNT_KEY_LEN..].copy_from_slice(&storage_key.to_be_bytes::<WORD_INDEX_LEN>());

        let encoded = Encode::encode(key);
        assert_eq!(encoded, bytes);

        let decoded: AddressStorageKey = Decode::decode(&encoded).unwrap();
        assert_eq!(decoded, key);
    }

    #[test]
    fn test_address_storage_key_rand() {
        let mut bytes = [0u8; ACCOUNT_WORD_LEN];
        rng().fill(bytes.as_mut_slice());
        let key = AddressStorageKey::arbitrary(&mut Unstructured::new(&bytes)).unwrap();
        assert_eq!(bytes, Encode::encode(key));
    }
}
