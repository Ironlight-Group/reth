//! State conversion at the evm2 execution boundary.

use alloy_primitives::keccak256;
use reth_primitives_traits::{account_key, hashed_account_key, hashed_word_index, Account};
use reth_trie_common::{HashedPostState, HashedStorage};

pub use evm2::block::{AccountUpdate, BlockState, BundleSource, StateUpdate, TransactionChanges};

/// Hashes a transaction's state update into the trie update consumed by state root tasks.
pub fn state_update_to_hashed_post_state(update: &StateUpdate) -> HashedPostState {
    let mut hashed_state = HashedPostState::with_capacity(update.accounts.len());
    for account in &update.accounts {
        let hashed_address = keccak256(account.address);
        let destroyed = account.current.is_none();
        let info = account.current.clone().unwrap_or_default();
        let unchanged = account.original.as_ref() == Some(&info);
        // A deletion is explicit: an account that ends up empty is still present unless the
        // producer removed it, as EIP-161 does from Spurious Dragon on.
        if destroyed {
            hashed_state.accounts.insert(hashed_address, None);
        } else if !unchanged {
            hashed_state.accounts.insert(hashed_address, Some(Account::from(&info)));
        }
        if !destroyed && !account.storage.is_empty() {
            hashed_state.storages.insert(
                hashed_account_key(account_key(&account.address)),
                HashedStorage::from_iter(
                    account
                        .storage
                        .iter()
                        .map(|(key, slot)| (hashed_word_index(*key), slot.present_value)),
                ),
            );
        }
    }
    hashed_state
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use alloy_primitives::{Address, B256, U256};
    use evm2::evm::{AccountChanges, AccountInfo, StorageOverlay, StorageSlot, Tracked};
    use reth_trie_common::{KeccakKeyHasher, MultiProofTargetsV2, ProofV2Target};

    type StorageKeys = Vec<(B256, Vec<B256>)>;

    fn sorted(mut keys: StorageKeys) -> StorageKeys {
        for (_, slots) in &mut keys {
            slots.sort();
        }
        keys.sort();
        keys
    }

    #[test]
    fn proof_targets_name_the_storage_keys_the_hashed_state_holds() {
        let mut storage = StorageOverlay::default();
        for (slot, original, current) in [(1u64, 0u64, 5u64), (7, 3, 3), (9, 2, 0)] {
            storage.slots.insert(
                U256::from(slot),
                StorageSlot {
                    value: Tracked::from_parts(U256::from(original), U256::from(current)),
                    ..Default::default()
                },
            );
        }
        let original = AccountInfo::default();
        let current = AccountInfo { nonce: 1, ..Default::default() };
        let changed = AccountChanges {
            address: Address::repeat_byte(0x11),
            original: Some(&original),
            current: Some(&current),
            created: false,
            selfdestructed: false,
            touched: true,
            code: None,
            storage: &storage,
        };
        let storage_only = AccountChanges {
            address: Address::repeat_byte(0x22),
            current: Some(&original),
            ..changed
        };

        let mut block = BlockState::new();
        let mut update = StateUpdate::default();
        for changes in [changed, storage_only] {
            block.commit_account_changes(changes, Some(&mut update));
        }
        let bundle = block.into_bundle();
        let (targets, _) = MultiProofTargetsV2::from_account_changes([changed, storage_only]);

        let targeted = sorted(
            targets
                .storage_targets
                .iter()
                .map(|(owner, slots)| (*owner, slots.iter().map(ProofV2Target::key).collect()))
                .collect(),
        );
        let held = |state: HashedPostState| {
            sorted(
                state
                    .storages
                    .into_iter()
                    .map(|(owner, storage)| (owner, storage.storage.into_keys().collect()))
                    .collect(),
            )
        };
        assert_eq!(targeted.len(), 2);
        assert_eq!(targeted, held(state_update_to_hashed_post_state(&update)));
        assert_eq!(
            targeted,
            held(HashedPostState::from_bundle_state::<KeccakKeyHasher>(
                &bundle.state,
                &bundle.storage
            ))
        );
    }
}
