use alloy_primitives::U256;
use reth_primitives_traits::{AccountKey, ValueWithSubKey, WordIndex};

/// Encoded width of an [`AccountKey`].
pub const ACCOUNT_KEY_LEN: usize = size_of::<AccountKey>();

/// Encoded width of a [`WordIndex`].
pub const WORD_INDEX_LEN: usize = size_of::<WordIndex>();

/// Encoded width of an [`AccountKey`] followed by a [`WordIndex`].
pub const ACCOUNT_WORD_LEN: usize = ACCOUNT_KEY_LEN + WORD_INDEX_LEN;

/// Storage entry as it is saved in the static files.
///
/// [`WordIndex`] is the subkey.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "arbitrary"), derive(arbitrary::Arbitrary))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(test, feature = "reth-codec"), reth_codecs::add_arbitrary_tests(compact))]
pub struct StorageBeforeTx {
    /// Account that owns the storage entry. Acts as `DupSort::SubKey` in static files.
    pub address: AccountKey,
    /// Word index within the account.
    pub key: WordIndex,
    /// Value on storage key.
    pub value: U256,
}

impl ValueWithSubKey for StorageBeforeTx {
    type SubKey = WordIndex;

    fn get_subkey(&self) -> Self::SubKey {
        self.key
    }
}

// NOTE: Removing reth_codec and manually encode subkey
// and compress second part of the value. If we have compression
// over whole value (Even SubKey) that would mess up fetching of values with seek_by_key_subkey
#[cfg(any(test, feature = "reth-codec"))]
impl reth_codecs::Compact for StorageBeforeTx {
    fn to_compact<B>(&self, buf: &mut B) -> usize
    where
        B: bytes::BufMut + AsMut<[u8]>,
    {
        buf.put_slice(&self.address.to_be_bytes());
        buf.put_slice(&self.key.to_be_bytes());
        self.value.to_compact(buf) + ACCOUNT_WORD_LEN
    }

    fn from_compact(buf: &[u8], len: usize) -> (Self, &[u8]) {
        let (address, rest) = buf.split_first_chunk().expect("an entry starts with its account");
        let (key, rest) = rest.split_first_chunk().expect("a word index follows the account");
        let (address, key) = (AccountKey::from_be_bytes(*address), WordIndex::from_be_bytes(*key));
        let (value, out) = U256::from_compact(rest, len - ACCOUNT_WORD_LEN);
        (Self { address, key, value }, out)
    }
}

#[cfg(any(test, feature = "reth-codec"))]
reth_codecs::impl_compression_for_compact!(StorageBeforeTx);
