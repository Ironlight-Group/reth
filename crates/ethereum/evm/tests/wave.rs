//! Wave execution tests.

use alloy_consensus::{constants::ETH_TO_WEI, TxLegacy};
use alloy_primitives::{address, Address, Bytes, TxKind, U256};
use evm2::evm::{AccountInfo, InMemoryDB};
use reth_chainspec::{ChainSpecBuilder, MAINNET};
use reth_ethereum_primitives::{Block, BlockBody, Transaction};
use reth_evm::{BlockExecutor, BlockValidationError, ConfigureEvm};
use reth_evm_ethereum::EthEvmConfig;
use reth_primitives_traits::{Block as _, RecoveredBlock};
use reth_testing_utils::generators::{self, sign_tx_with_key_pair};
use std::{num::NonZeroUsize, sync::Arc};

/// A block of a transfer, a transaction whose gas limit is above the block's, and two more
/// transfers, with the database its sender is funded in.
fn block_with_an_over_limit_transaction() -> (EthEvmConfig, InMemoryDB, RecoveredBlock<Block>) {
    let chain_spec = Arc::new(ChainSpecBuilder::from(&*MAINNET).cancun_activated().build());

    let sender_key_pair = generators::generate_key(&mut generators::rng());
    let sender_address =
        Address::from_raw_public_key(&sender_key_pair.public_key().serialize_uncompressed()[1..]);
    let mut db = InMemoryDB::default();
    db.insert_account_info(
        &sender_address,
        AccountInfo { balance: U256::from(ETH_TO_WEI), ..Default::default() },
    );

    let mut header = chain_spec.genesis_header().clone();
    header.gas_limit = 1_500_000;
    let transactions = [(0, 21_000), (1, 2_500_000), (1, 21_000), (2, 21_000)]
        .into_iter()
        .map(|(nonce, gas_limit)| {
            sign_tx_with_key_pair(
                sender_key_pair,
                Transaction::Legacy(TxLegacy {
                    chain_id: Some(chain_spec.chain.id()),
                    nonce,
                    gas_price: header.base_fee_per_gas.unwrap().into(),
                    gas_limit,
                    to: TxKind::Call(address!("0x000000000000000000000000000000000000beef")),
                    value: U256::ONE,
                    input: Bytes::new(),
                }),
            )
        })
        .collect();
    let block = Block { header, body: BlockBody { transactions, ..Default::default() } }
        .try_into_recovered()
        .unwrap();

    (EthEvmConfig::new(chain_spec), db, block)
}

#[test]
fn a_wave_without_stop_ends_at_its_first_error() {
    let (evm_config, mut db, block) = block_with_an_over_limit_transaction();
    let mut executor = evm_config.executor_for_block(&mut db, &block).unwrap();
    executor.apply_pre_execution_changes().unwrap();
    assert_eq!(executor.next_wave_len(), NonZeroUsize::MIN);

    let results = executor.execute_wave(block.transactions_recovered(), None);

    assert_eq!(results.len(), 2);
    assert!(matches!(results[0], (0, Ok(_))));
    assert!(matches!(
        &results[1],
        (1, Err(err)) if matches!(
            err.as_validation(),
            Some(BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
                transaction_gas_limit: 2_500_000,
                block_available_gas: 1_479_000,
            })
        )
    ));
    assert_eq!(executor.receipts().len(), 1);
}

#[test]
fn a_wave_with_stop_runs_past_an_error_and_leaves_out_what_stop_cuts() {
    let (evm_config, mut db, block) = block_with_an_over_limit_transaction();
    let mut executor = evm_config.executor_for_block(&mut db, &block).unwrap();
    executor.apply_pre_execution_changes().unwrap();

    let mut asked = Vec::new();
    let results = executor.execute_wave(
        block.transactions_recovered(),
        Some(&mut |executor, index| {
            asked.push((index, executor.receipts().len()));
            index == 3
        }),
    );

    assert_eq!(asked, [(0, 0), (1, 1), (2, 1), (3, 2)]);
    assert_eq!(results.len(), 3);
    assert!(matches!(results[0], (0, Ok(_))));
    assert!(matches!(
        &results[1],
        (1, Err(err)) if matches!(
            err.as_validation(),
            Some(BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
                transaction_gas_limit: 2_500_000,
                block_available_gas: 1_479_000,
            })
        )
    ));
    assert!(matches!(results[2], (2, Ok(_))));
    assert_eq!(executor.receipts().len(), 2);
}
