//! EVM database types used by the RPC state cache, and the refusal of state and block overrides.

use crate::EthApiError;
use alloy_eip7928::{bal::DecodedBal, BlockAccessIndex};
use alloy_rpc_types_eth::{state::StateOverride, BlockOverrides};
use evm2::{
    account_key,
    evm::{Bal as EvmBal, CacheDB, Db, DynDatabase},
    word_index,
};
use reth_evm::database::StateProviderDatabase;
use reth_storage_api::{EvmStateProviderAdapter, StateProviderBox};
use std::sync::Arc;

/// Helper alias type for cached state access.
pub type StateCacheDb =
    CacheDB<Db<StateProviderDatabase<EvmStateProviderAdapter<StateProviderBox>>>>;

/// Why RPC calls refuse overrides (rbc-rpc, user 2026-11-30).
const OVERRIDES_UNSUPPORTED: &str = "state and block overrides are not supported";

/// Refuses RPC block overrides that set any field.
pub fn refuse_block_overrides(overrides: &BlockOverrides) -> Result<(), EthApiError> {
    if *overrides == BlockOverrides::default() {
        Ok(())
    } else {
        Err(EthApiError::Unsupported(OVERRIDES_UNSUPPORTED))
    }
}

/// Refuses RPC state overrides that name any account.
pub fn refuse_state_overrides(overrides: &StateOverride) -> Result<(), EthApiError> {
    if overrides.is_empty() {
        Ok(())
    } else {
        Err(EthApiError::Unsupported(OVERRIDES_UNSUPPORTED))
    }
}

/// Attaches `bal` to the database, positioned at the state right before the transaction at
/// `tx_index`.
///
/// Reads served by the attached BAL reflect all writes prior to the transaction, including the
/// block's pre-execution system calls. Reads not covered by the BAL fall back to the underlying
/// database, which holds the correct values for all state the block does not touch.
///
/// Note: changes must not be committed to the database afterwards, because the attached BAL takes
/// precedence over committed state when serving reads.
#[inline]
pub fn attach_bal_before_tx<DB: DynDatabase>(
    db: &mut CacheDB<DB>,
    bal: &DecodedBal<Arc<EvmBal>>,
    tx_index: usize,
) {
    let index = BlockAccessIndex::from_tx_index(tx_index as u64);
    // Storage reads name an account id, which the address-keyed BAL cannot answer for, so the
    // cache holds each BAL slot at `index` instead.
    for (address, account) in &bal.as_bal().accounts {
        let storage = db.cache.storage.entry(account_key(address)).or_default();
        for (slot, changes) in &account.storage.storage {
            let Ok(word) = word_index(slot) else { continue };
            match changes.get(index) {
                Some(value) => storage.slots.insert(word, *value),
                None => storage.slots.remove(&word),
            };
        }
    }
    db.bal_context.set_bal(bal.as_bal().clone());
    db.bal_context.set_allow_db_fallback(true);
    db.bal_context.set_bal_index(index);
}

#[cfg(test)]
mod tests {

    use super::*;
    use alloy_eip7928::{BalanceChange, StorageChange};
    use alloy_primitives::{Address, Bytes, U256};
    use alloy_rpc_types_eth::state::AccountOverride;
    use evm2::evm::{AccountBal, AccountInfo, Bal, BalChanges, InMemoryDB};
    use reth_primitives_traits::{account_key, WordIndex};

    /// The word index of a slot below 2^32.
    fn word(slot: U256) -> WordIndex {
        slot.to()
    }

    #[test]
    fn overrides_are_refused_unless_empty() {
        assert!(refuse_block_overrides(&BlockOverrides::default()).is_ok());
        assert!(refuse_state_overrides(&StateOverride::default()).is_ok());

        let block = BlockOverrides { number: Some(U256::ONE), ..Default::default() };
        assert!(matches!(refuse_block_overrides(&block), Err(EthApiError::Unsupported(_))));

        let balance = AccountOverride { balance: Some(U256::ONE), ..Default::default() };
        let state = StateOverride::from_iter([(Address::with_last_byte(1), balance)]);
        assert!(matches!(refuse_state_overrides(&state), Err(EthApiError::Unsupported(_))));
    }

    #[test]
    fn attach_bal_before_tx_serves_positioned_reads() {
        let covered = Address::with_last_byte(1);
        let uncovered = Address::with_last_byte(2);
        let written_slot = U256::ONE;
        let read_slot = U256::from(2);

        // pre-block state
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            &covered,
            AccountInfo { balance: U256::from(7), nonce: 5, ..Default::default() },
        );
        db.insert_account_storage(&covered, &written_slot, &U256::from(11));
        db.insert_account_storage(&covered, &read_slot, &U256::from(99));
        db.insert_account_info(
            &uncovered,
            AccountInfo { balance: U256::from(3), ..Default::default() },
        );

        // tx 1 writes the slot, tx 2 changes the balance
        let mut account = AccountBal::default();
        account.storage.storage.insert(
            written_slot,
            BalChanges::new(vec![StorageChange::new(
                BlockAccessIndex::from_tx_index(1),
                U256::from(42),
            )]),
        );
        account.account_info.balance = BalChanges::new(vec![BalanceChange::new(
            BlockAccessIndex::from_tx_index(2),
            U256::from(1000),
        )]);
        let mut bal = Bal::default();
        bal.accounts.insert(covered, account);
        let bal = DecodedBal::new(Arc::new(bal), Bytes::new());

        let mut state = CacheDB::new(db);

        // before tx 0, none of the block's writes are visible
        attach_bal_before_tx(&mut state, &bal, 0);
        assert_eq!(
            state.get_storage(&account_key(&covered), &word(written_slot)).unwrap(),
            U256::from(11)
        );
        assert_eq!(state.get_account(&covered).unwrap().unwrap().balance, U256::from(7));

        // before tx 2, the storage write of tx 1 is visible, the balance change of tx 2 is not
        attach_bal_before_tx(&mut state, &bal, 2);
        assert_eq!(
            state.get_storage(&account_key(&covered), &word(written_slot)).unwrap(),
            U256::from(42)
        );
        assert_eq!(state.get_account(&covered).unwrap().unwrap().balance, U256::from(7));

        // before tx 3, the balance change of tx 2 is visible
        attach_bal_before_tx(&mut state, &bal, 3);
        assert_eq!(state.get_account(&covered).unwrap().unwrap().balance, U256::from(1000));

        // reads not covered by the BAL fall back to the underlying database
        assert_eq!(
            state.get_storage(&account_key(&covered), &word(read_slot)).unwrap(),
            U256::from(99)
        );
        assert_eq!(state.get_account(&uncovered).unwrap().unwrap().balance, U256::from(3));
    }
}
