use alloy_primitives::U256;
use reth_primitives_traits::{AccountKey, StorageKey, ValueWithSubKey, WordIndex};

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
        buf.put_slice(&StorageKey::new(self.address, self.key).to_be_bytes());
        self.value.to_compact(buf) + StorageKey::ENCODED_LEN
    }

    fn from_compact(buf: &[u8], len: usize) -> (Self, &[u8]) {
        let (key, rest) = buf.split_first_chunk().expect("an entry starts with its storage key");
        let key = StorageKey::from_be_bytes(*key);
        let (value, out) = U256::from_compact(rest, len - StorageKey::ENCODED_LEN);
        (Self { address: key.account(), key: key.word(), value }, out)
    }
}

#[cfg(any(test, feature = "reth-codec"))]
reth_codecs::impl_compression_for_compact!(StorageBeforeTx);
