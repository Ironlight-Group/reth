//! Immutable snapshots produced by txpool-driven state prewarming.

use alloy_primitives::{Address, StorageValue, B256};
use reth_evm::cached::CachedReads;
use reth_primitives_traits::{Account, AccountKey, Bytecode, WordIndex};
use std::sync::Arc;

/// A deep, immutable txpool-prewarm cache snapshot for one parent state.
///
/// Wraps the [`CachedReads`] collected by speculative execution so cache tiers can serve lookups
/// from it directly.
#[derive(Clone, Debug)]
pub struct TxPoolPrewarmCacheSnapshot {
    parent_hash: B256,
    reads: Arc<CachedReads>,
}

impl TxPoolPrewarmCacheSnapshot {
    /// Creates a snapshot of `reads` collected against `parent_hash`'s state.
    pub const fn new(parent_hash: B256, reads: Arc<CachedReads>) -> Self {
        Self { parent_hash, reads }
    }

    /// Returns the hash of the state this snapshot was warmed against.
    pub const fn parent_hash(&self) -> B256 {
        self.parent_hash
    }

    /// Returns a cached account, preserving cached non-existence.
    pub fn account(&self, address: &Address) -> Option<Option<Account>> {
        self.reads.accounts.get(address).map(|account| account.as_ref().map(Account::from))
    }

    /// Returns a cached storage value, preserving cached zero values.
    pub fn storage(&self, account: AccountKey, word: WordIndex) -> Option<StorageValue> {
        self.reads.storage.get(&account)?.get(&word).copied()
    }

    /// Returns cached bytecode.
    ///
    /// [`CachedReads`] stores empty bytecode for code it could not find, so an empty entry reads
    /// as a miss and the caller's fallback tier decides.
    pub fn bytecode(&self, code_hash: &B256) -> Option<Option<Bytecode>> {
        let code = self.reads.contracts.get(code_hash)?;
        (!code.is_empty()).then(|| Some(Bytecode(code.clone())))
    }

    /// Returns `(accounts, storage slots, bytecodes)` in the snapshot.
    pub fn entry_counts(&self) -> (usize, usize, usize) {
        (self.reads.accounts.len(), self.reads.storage_len(), self.reads.contracts.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::U256;
    use reth_evm::cached::{AccountInfo, Bytecode as EvmBytecode};
    use reth_primitives_traits::account_key;

    #[test]
    fn lookups_preserve_cache_semantics() {
        let owner = Address::repeat_byte(0x01);
        let missing = Address::repeat_byte(0x02);
        let code_hash = B256::repeat_byte(0x0C);
        let empty_code_hash = B256::repeat_byte(0x0D);

        let mut reads = CachedReads::default();
        reads.insert_account(owner, AccountInfo { nonce: 3, ..Default::default() });
        reads.insert_storage(account_key(&owner), [(1, U256::from(7)), (2, U256::ZERO)]);
        reads.accounts.insert(missing, None);
        reads.contracts.insert(code_hash, EvmBytecode::new_legacy([0xef, 0x01].into()));
        reads.contracts.insert(empty_code_hash, EvmBytecode::default());

        let snapshot = TxPoolPrewarmCacheSnapshot::new(B256::ZERO, Arc::new(reads));

        assert_eq!(snapshot.account(&owner).unwrap().unwrap().nonce, 3);
        assert_eq!(snapshot.account(&missing), Some(None), "non-existence is a cacheable fact");
        assert_eq!(snapshot.account(&Address::repeat_byte(0x03)), None);

        let (owner_id, missing_id) = (account_key(&owner), account_key(&missing));
        assert_eq!(snapshot.storage(owner_id, 1), Some(U256::from(7)));
        assert_eq!(snapshot.storage(owner_id, 2), Some(U256::ZERO), "zero values are hits");
        assert_eq!(snapshot.storage(owner_id, 9), None);
        assert_eq!(snapshot.storage(missing_id, 1), None);

        let code = snapshot.bytecode(&code_hash).unwrap().unwrap();
        assert!(code.is_legacy());
        assert_eq!(code.original_bytes().as_ref(), &[0xef, 0x01]);
        assert_eq!(snapshot.bytecode(&empty_code_hash), None, "empty code reads as a miss");
        assert_eq!(snapshot.bytecode(&B256::repeat_byte(0x0E)), None);

        assert_eq!(snapshot.entry_counts(), (2, 2, 2));
    }
}
