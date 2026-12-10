//! Block verification tests.

use alloy_consensus::{constants::ETH_TO_WEI, TxLegacy};
use alloy_primitives::{address, Address, Bytes, TxKind, U256};
use evm2::evm::{AccountInfo, InMemoryDB};
use reth_chainspec::{ChainSpecBuilder, MAINNET};
use reth_ethereum_primitives::{Block, BlockBody, Transaction};
use reth_evm::{BlockExecutionError, BlockExecutor, BlockValidationError, ConfigureEvm};
use reth_evm_ethereum::EthEvmConfig;
use reth_primitives_traits::{Block as _, RecoveredBlock};
use reth_testing_utils::generators::{self, sign_tx_with_key_pair};
use std::sync::Arc;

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
fn verify_ends_at_its_first_error() {
    let (evm_config, mut db, block) = block_with_an_over_limit_transaction();
    let mut executor = evm_config.executor_for_block(&mut db, &block).unwrap();
    executor.apply_pre_execution_changes().unwrap();

    let mut waves = Vec::new();
    let err = executor
        .verify(block.transactions_recovered(), |ran, receipts| {
            waves.push((ran, receipts.len()));
            Ok(())
        })
        .unwrap_err();

    assert_eq!(waves, [(1, 1)]);
    assert!(matches!(
        err.as_validation(),
        Some(BlockValidationError::TransactionGasLimitMoreThanAvailableBlockGas {
            transaction_gas_limit: 2_500_000,
            block_available_gas: 1_479_000,
        })
    ));
    assert_eq!(executor.receipts().len(), 1);
}

#[test]
fn verify_ends_at_the_first_error_of_on_wave() {
    let (evm_config, mut db, block) = block_with_an_over_limit_transaction();
    let mut executor = evm_config.executor_for_block(&mut db, &block).unwrap();
    executor.apply_pre_execution_changes().unwrap();

    let mut calls = 0;
    let err = executor
        .verify(block.transactions_recovered(), |_, _| {
            calls += 1;
            Err(BlockExecutionError::msg("stop"))
        })
        .unwrap_err();

    assert_eq!(calls, 1);
    assert!(err.to_string().contains("stop"));
    assert_eq!(executor.receipts().len(), 1);
}
