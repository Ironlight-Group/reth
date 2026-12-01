//! Requests this chain refuses: `eth_` storage reads, state and block overrides, and execution
//! witnesses.

use super::EthApiError;
use alloy_rpc_types_eth::{simulate::SimBlock, state::StateOverride, BlockOverrides};

/// Refusal of the `eth_` storage methods: storage is keyed by account id and word index, which an
/// address and a 32-byte slot do not name.
pub const fn storage_by_address_unsupported() -> EthApiError {
    EthApiError::Unsupported(
        "storage is keyed by account id, so the eth_ storage methods are not served",
    )
}

/// Refusal of `debug_executionWitness`: the chain has no state trie, so there are no trie nodes to
/// witness.
pub const fn execution_witness_unsupported() -> EthApiError {
    EthApiError::Unsupported("the chain has no state trie, so execution witnesses are not served")
}

/// Refuses RPC block overrides that set any field.
pub fn refuse_block_overrides(overrides: &BlockOverrides) -> Result<(), EthApiError> {
    if *overrides == BlockOverrides::default() {
        Ok(())
    } else {
        Err(overrides_unsupported())
    }
}

/// Refuses RPC state overrides that name any account.
pub fn refuse_state_overrides(overrides: &StateOverride) -> Result<(), EthApiError> {
    if overrides.is_empty() {
        Ok(())
    } else {
        Err(overrides_unsupported())
    }
}

/// Refuses the block and state overrides of `eth_simulateV1` blocks.
///
/// Must run before [`sanitize_chain`](crate::simulate::sanitize_chain), which sets `number` and
/// `time` on every block.
pub fn refuse_simulate_overrides<T>(blocks: &[SimBlock<T>]) -> Result<(), EthApiError> {
    for block in blocks {
        if let Some(overrides) = &block.block_overrides {
            refuse_block_overrides(overrides)?;
        }
        if let Some(overrides) = &block.state_overrides {
            refuse_state_overrides(overrides)?;
        }
    }
    Ok(())
}

/// Refusal of state and block overrides (rbc-rpc DC 12).
const fn overrides_unsupported() -> EthApiError {
    EthApiError::Unsupported("state and block overrides are not supported")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cache::db::apply_state_overrides, error::StateOverrideError};
    use alloy_primitives::{Address, U256};
    use alloy_rpc_types_eth::state::AccountOverride;
    use evm2::evm::{CacheDB, EmptyDB};

    #[test]
    fn state_overrides_are_refused_before_applying() {
        let address = Address::with_last_byte(1);
        let balance = AccountOverride { balance: Some(U256::ONE), ..Default::default() };
        let mut db = CacheDB::new(EmptyDB::default());

        let err = apply_state_overrides(StateOverride::from_iter([(address, balance)]), &mut db)
            .unwrap_err();
        assert!(
            matches!(
                err,
                StateOverrideError::Refused(EthApiError::Unsupported(
                    "state and block overrides are not supported"
                ))
            ),
            "{err}"
        );
        assert!(db.cache.accounts.is_empty());

        apply_state_overrides(StateOverride::default(), &mut db).unwrap();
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
}
