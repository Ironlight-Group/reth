//! Logical table dumps of a fixed workload, compared against a golden file.
//!
//! The workload destroys no account. It runs through the staged pipeline under storage v1 and
//! storage v2, and through `save_blocks` under storage v2. Every run must leave the same logical
//! rows in the plain state, changeset and history tables, whatever backend holds them.
//!
//! Set `UPDATE_TABLE_DUMP=1` to rewrite `tests/table_dump.golden`.

use alloy_consensus::{constants::ETH_TO_WEI, Header, SignableTransaction, TxEip1559};
use alloy_eips::eip1559::INITIAL_BASE_FEE;
use alloy_genesis::{Genesis, GenesisAccount};
use alloy_primitives::{bytes, Address, Bytes, TxKind, B256, U256};
use reth_chain_state::ExecutedBlock;
use reth_chainspec::{ChainSpec, ChainSpecBuilder, MAINNET};
use reth_config::config::StageConfig;
use reth_consensus::noop::NoopConsensus;
use reth_db_api::{cursor::DbCursorRO, tables, transaction::DbTx};
use reth_db_common::init::init_genesis;
use reth_downloaders::{
    bodies::bodies::BodiesDownloaderBuilder, file_client::FileClient,
    headers::reverse_headers::ReverseHeadersDownloaderBuilder,
};
use reth_ethereum_primitives::{Block, BlockBody, Transaction, TransactionSigned};
use reth_evm::{database::StateProviderDatabase, execute::Executor, ConfigureEvm};
use reth_evm_ethereum::EthEvmConfig;
use reth_network_p2p::{
    bodies::downloader::BodyDownloader,
    headers::downloader::{HeaderDownloader, SyncTarget},
};
use reth_primitives_traits::{
    crypto::secp256k1::sign_message, proofs::calculate_transaction_root, SealedBlock,
    SignerRecoverable,
};
use reth_provider::{
    test_utils::{create_test_provider_factory_with_chain_spec, MockNodeTypesWithDB},
    BlockNumReader, DBProvider, DatabaseProviderFactory, HeaderProvider, MetadataWriter,
    ProviderFactory, RocksDBProviderFactory, SaveBlocksInput,
};
use reth_prune_types::PruneModes;
use reth_stages::sets::DefaultStages;
use reth_stages_api::{Pipeline, StageId, StageSet};
use reth_static_file::StaticFileProducer;
use reth_storage_api::{
    ChangeSetReader, StateProvider, StorageChangeSetReader, StorageSettings, StorageSettingsCache,
};
use reth_trie::SortedTrieData;
use std::{fmt::Write, path::PathBuf, sync::Arc};
use tokio::sync::watch;

type Factory = ProviderFactory<MockNodeTypesWithDB>;

/// Counter contract from `tests/pipeline.rs`: `increment()` adds one to slot 0.
const COUNTER_CODE: Bytes = bytes!(
    "6080604052348015600e575f5ffd5b50600436106030575f3560e01c806306661abd146034578063d09de08a14604e575b5f5ffd5b603a6056565b604051604591906089565b60405180910390f35b6054605b565b005b5f5481565b60015f5f828254606a919060cd565b92505081905550565b5f819050919050565b6083816073565b82525050565b5f602082019050609a5f830184607c565b92915050565b7f4e487b71000000000000000000000000000000000000000000000000000000005f52601160045260245ffd5b5f60d5826073565b915060de836073565b925082820190508082111560f35760f260a0565b5b9291505056fea2646970667358221220576016d010ec2f4f83b992fb97d16efd1bc54110c97aa5d5cb47d20d3b39a35264736f6c634300081f0033"
);
const INCREMENT_SELECTOR: [u8; 4] = [0xd0, 0x9d, 0xe0, 0x8a];
const COUNT_SELECTOR: [u8; 4] = [0x06, 0x66, 0x1a, 0xbd];

/// `sstore(calldataload(0), calldataload(32))`: writes any slot with any value.
const SETTER_CODE: Bytes = bytes!("6020355f355500");

/// Init code that stores 42 in slot 0 and deploys a one-byte `STOP` contract.
const CREATE_CODE: Bytes = bytes!("602a5f5560015ff3");

const COUNTER: Address = Address::repeat_byte(0x42);
const SETTER: Address = Address::repeat_byte(0x43);
const RECIPIENT: Address = Address::repeat_byte(0x11);
const UNTOUCHED: Address = Address::repeat_byte(0x12);
const BENEFICIARY: Address = Address::repeat_byte(0xfe);
const SIGNER_KEY: B256 = B256::repeat_byte(0x07);

const NUM_BLOCKS: u64 = 6;

fn sign(tx: TxEip1559) -> TransactionSigned {
    let tx = Transaction::Eip1559(tx);
    let signature = sign_message(SIGNER_KEY, tx.signature_hash()).unwrap();
    tx.into_signed(signature).into()
}

fn signer() -> Address {
    sign(TxEip1559::default()).recover_signer().unwrap()
}

fn chain_spec() -> Arc<ChainSpec> {
    let funded =
        GenesisAccount { balance: U256::from(ETH_TO_WEI) * U256::from(1000), ..Default::default() };
    let counter = GenesisAccount { code: Some(COUNTER_CODE), ..Default::default() };
    let setter = GenesisAccount {
        code: Some(SETTER_CODE),
        storage: Some(
            [
                (B256::with_last_byte(1), B256::with_last_byte(7)),
                (B256::with_last_byte(2), B256::with_last_byte(9)),
            ]
            .into(),
        ),
        ..Default::default()
    };
    Arc::new(
        ChainSpecBuilder::default()
            .chain(MAINNET.chain)
            .genesis(Genesis {
                alloc: [(signer(), funded), (COUNTER, counter), (SETTER, setter)].into(),
                ..MAINNET.genesis.clone()
            })
            .shanghai_activated()
            .build(),
    )
}

/// One call of the workload: the target, the value and the calldata. `None` deploys a contract.
type Call = (Option<Address>, U256, Bytes);

fn set(key: U256, value: U256) -> Call {
    let mut input = Vec::with_capacity(64);
    input.extend_from_slice(&key.to_be_bytes::<32>());
    input.extend_from_slice(&value.to_be_bytes::<32>());
    (Some(SETTER), U256::ZERO, input.into())
}

/// The calls of each block. Block 5 is empty.
fn workload() -> Vec<Vec<Call>> {
    let eth = U256::from(ETH_TO_WEI);
    let increment: Call = (Some(COUNTER), U256::ZERO, INCREMENT_SELECTOR.into());
    let high_key = U256::from(u32::MAX);
    let mid_key = U256::from(1u32 << 31);
    vec![
        // A new account, a first write and a word cleared to zero.
        vec![
            (Some(RECIPIENT), eth, Bytes::new()),
            increment.clone(),
            set(U256::from(1), U256::ZERO),
        ],
        // A changed word and two new words at the top of the key space.
        vec![
            increment.clone(),
            set(U256::from(2), U256::from(0x1234)),
            set(high_key, U256::from(5)),
            set(mid_key, U256::from(6)),
        ],
        // A deployment that writes storage, a cleared word written again, an existing account.
        vec![
            (None, U256::ZERO, CREATE_CODE),
            set(U256::from(1), U256::from(3)),
            (Some(RECIPIENT), eth, Bytes::new()),
        ],
        // A word changed and restored in one block, a read, and an empty call to no account.
        vec![
            set(U256::from(2), U256::from(0x9999)),
            set(U256::from(2), U256::from(0x1234)),
            (Some(COUNTER), U256::ZERO, COUNT_SELECTOR.into()),
            (Some(UNTOUCHED), U256::ZERO, Bytes::new()),
        ],
        vec![],
        // Words cleared at the top of the key space, and one more increment.
        vec![set(high_key, U256::ZERO), increment, set(mid_key, U256::from(8))],
    ]
}

fn blocks(chain_spec: &ChainSpec, genesis_hash: B256) -> Vec<SealedBlock<Block>> {
    let mut nonce = 0;
    let mut parent_hash = genesis_hash;
    let mut blocks: Vec<SealedBlock<Block>> = Vec::new();
    for (index, calls) in workload().into_iter().enumerate() {
        let number = index as u64 + 1;
        let transactions = calls
            .into_iter()
            .map(|(to, value, input)| {
                let tx = sign(TxEip1559 {
                    chain_id: chain_spec.chain.id(),
                    nonce,
                    gas_limit: 200_000,
                    max_fee_per_gas: INITIAL_BASE_FEE as u128 + 10,
                    max_priority_fee_per_gas: 10,
                    to: to.map_or(TxKind::Create, TxKind::Call),
                    value,
                    input,
                    ..Default::default()
                });
                nonce += 1;
                tx
            })
            .collect::<Vec<_>>();
        let header = Header {
            parent_hash,
            number,
            beneficiary: BENEFICIARY,
            transactions_root: calculate_transaction_root(&transactions),
            gas_limit: 30_000_000,
            base_fee_per_gas: Some(INITIAL_BASE_FEE),
            timestamp: number * 12,
            ..Default::default()
        };
        let block: SealedBlock<Block> = SealedBlock::seal_parts(
            header,
            BlockBody { transactions, ommers: Vec::new(), withdrawals: None },
        );
        parent_hash = block.hash();
        blocks.push(block);
    }
    assert_eq!(blocks.len() as u64, NUM_BLOCKS);
    blocks
}

fn factory(chain_spec: Arc<ChainSpec>, settings: StorageSettings) -> eyre::Result<Factory> {
    let factory = create_test_provider_factory_with_chain_spec(chain_spec);
    factory.set_storage_settings_cache(settings);
    let provider = factory.database_provider_rw()?;
    provider.write_storage_settings(settings)?;
    provider.commit()?;
    init_genesis(&factory)?;
    Ok(factory)
}

/// Syncs the workload through the staged pipeline. The Merkle and hashing stages are off, as
/// they are on a chain that keeps no hashed state.
async fn run_pipeline(settings: StorageSettings) -> eyre::Result<Factory> {
    let chain_spec = chain_spec();
    let factory = factory(chain_spec.clone(), settings)?;
    let genesis = factory.sealed_header(0)?.expect("genesis exists");
    let file_client = Arc::new(FileClient::from_blocks(blocks(&chain_spec, genesis.hash())));
    let tip = file_client.tip().expect("tip");
    let consensus = NoopConsensus::arc();
    let stages_config = StageConfig::default();
    let runtime = reth_tasks::Runtime::test();

    let mut header_downloader = ReverseHeadersDownloaderBuilder::new(stages_config.headers)
        .build(file_client.clone(), consensus.clone())
        .into_task_with(&runtime);
    header_downloader.update_local_head(genesis);
    header_downloader.update_sync_target(SyncTarget::Tip(tip));
    let mut body_downloader = BodiesDownloaderBuilder::new(stages_config.bodies)
        .build(file_client, consensus.clone(), factory.clone())
        .into_task_with(&runtime);
    body_downloader.set_download_range(1..=NUM_BLOCKS)?;

    let (tip_tx, tip_rx) = watch::channel(B256::ZERO);
    let stages = DefaultStages::new(
        factory.clone(),
        tip_rx,
        consensus,
        header_downloader,
        body_downloader,
        EthEvmConfig::new(chain_spec),
        stages_config,
        PruneModes::default(),
        None,
    )
    .builder()
    .disable_all(&[
        StageId::MerkleUnwind,
        StageId::AccountHashing,
        StageId::StorageHashing,
        StageId::MerkleExecute,
    ]);
    let pipeline = Pipeline::<MockNodeTypesWithDB>::builder()
        .with_tip_sender(tip_tx)
        .with_max_block(NUM_BLOCKS)
        .with_fail_on_unwind(true)
        .add_stages(stages)
        .build(factory.clone(), StaticFileProducer::new(factory.clone(), PruneModes::default()));
    pipeline.set_tip(tip);
    let (_pipeline, result) = pipeline.run_as_fut(None).await;
    result?;
    Ok(factory)
}

/// Executes each block on the latest state and persists it with `save_blocks`, as the engine
/// does.
fn run_save_blocks(settings: StorageSettings) -> eyre::Result<Factory> {
    let chain_spec = chain_spec();
    let factory = factory(chain_spec.clone(), settings)?;
    let genesis_hash = factory.sealed_header(0)?.expect("genesis exists").hash();
    let evm_config = EthEvmConfig::new(chain_spec.clone());
    for block in blocks(&chain_spec, genesis_hash) {
        let number = block.number;
        let block = block.try_recover()?;
        let provider = factory.database_provider_rw()?;
        let output = {
            let state_provider = provider.latest();
            let db = StateProviderDatabase::new((&*state_provider).into_evm_state_provider());
            evm_config.batch_executor(db).execute(&block)?
        };
        let executed: ExecutedBlock =
            ExecutedBlock::new(Arc::new(block), Arc::new(output), SortedTrieData::default());
        provider.save_blocks(&SaveBlocksInput::new(
            vec![executed],
            number - 1,
            number - 1,
            number,
            number,
        ))?;
        provider.commit()?;
    }
    Ok(factory)
}

/// Renders a 4-byte account id or word index as 8 hex digits.
fn key4(value: u32) -> String {
    format!("{value:#010x}")
}

/// Renders the logical rows of the plain state, changeset and history tables. Changesets and
/// history are read from whichever backend the storage settings select.
fn dump_tables(factory: &Factory) -> eyre::Result<String> {
    let mut out = String::new();
    let provider = factory.provider()?;
    let tx = provider.tx_ref();
    let tip = provider.last_block_number()?;
    writeln!(out, "tip {tip}")?;

    writeln!(out, "\n[PlainAccountState] address nonce balance bytecode_hash")?;
    for row in tx.cursor_read::<tables::PlainAccountState>()?.walk(None)? {
        let (address, account) = row?;
        writeln!(
            out,
            "{address} {} {} {}",
            account.nonce,
            account.balance,
            account.bytecode_hash.map_or_else(|| "-".to_string(), |hash| hash.to_string())
        )?;
    }

    writeln!(out, "\n[PlainStorageState] account word value")?;
    for row in tx.cursor_dup_read::<tables::PlainStorageState>()?.walk(None)? {
        let (account, entry) = row?;
        writeln!(out, "{} {} {}", key4(account), key4(entry.key), entry.value)?;
    }

    writeln!(out, "\n[Bytecodes] hash length")?;
    for row in tx.cursor_read::<tables::Bytecodes>()?.walk(None)? {
        let (hash, code) = row?;
        writeln!(out, "{hash} {}", code.0.original_bytes().len())?;
    }

    writeln!(out, "\n[AccountChangeSets] block address nonce balance bytecode_hash")?;
    for (block, change) in provider.account_changesets_range(0..=tip)? {
        match change.info {
            Some(account) => writeln!(
                out,
                "{block} {} {} {} {}",
                change.address,
                account.nonce,
                account.balance,
                account.bytecode_hash.map_or_else(|| "-".to_string(), |hash| hash.to_string())
            )?,
            None => writeln!(out, "{block} {} absent", change.address)?,
        }
    }

    writeln!(out, "\n[StorageChangeSets] block account word value")?;
    for (key, entry) in provider.storage_changesets_range(0..=tip)? {
        writeln!(
            out,
            "{} {} {} {}",
            key.block_number(),
            key4(key.address()),
            key4(entry.key),
            entry.value
        )?;
    }

    let blocks = |list: &tables::BlockNumberList| format!("{:?}", list.iter().collect::<Vec<_>>());
    let mut accounts_history = Vec::new();
    let mut storages_history = Vec::new();
    if provider.cached_storage_settings().storage_v2 {
        let rocksdb = factory.rocksdb_provider();
        for row in rocksdb.iter::<tables::AccountsHistory>()? {
            accounts_history.push(row?);
        }
        for row in rocksdb.iter::<tables::StoragesHistory>()? {
            storages_history.push(row?);
        }
    } else {
        for row in tx.cursor_read::<tables::AccountsHistory>()?.walk(None)? {
            accounts_history.push(row?);
        }
        for row in tx.cursor_read::<tables::StoragesHistory>()?.walk(None)? {
            storages_history.push(row?);
        }
    }
    writeln!(out, "\n[AccountsHistory] address highest_block blocks")?;
    for (key, list) in &accounts_history {
        writeln!(out, "{} {} {}", key.key, key.highest_block_number, blocks(list))?;
    }
    writeln!(out, "\n[StoragesHistory] account word highest_block blocks")?;
    for (key, list) in &storages_history {
        writeln!(
            out,
            "{} {} {} {}",
            key4(key.address),
            key4(key.sharded_key.key),
            key.sharded_key.highest_block_number,
            blocks(list)
        )?;
    }
    Ok(out)
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/table_dump.golden")
}

#[tokio::test(flavor = "multi_thread")]
async fn fixed_workload_table_dump_matches_golden() -> eyre::Result<()> {
    let pipeline_v1 = dump_tables(&run_pipeline(StorageSettings::v1()).await?)?;
    let pipeline_v2 = dump_tables(&run_pipeline(StorageSettings::v2()).await?)?;
    let save_blocks_v2 = dump_tables(&run_save_blocks(StorageSettings::v2())?)?;

    assert_eq!(pipeline_v1, pipeline_v2, "pipeline dumps differ between storage v1 and v2");
    assert_eq!(pipeline_v2, save_blocks_v2, "pipeline and save_blocks dumps differ");

    if std::env::var_os("UPDATE_TABLE_DUMP").is_some() {
        std::fs::write(golden_path(), &pipeline_v1)?;
    }
    let golden = std::fs::read_to_string(golden_path())?;
    assert_eq!(pipeline_v1, golden, "table dump differs from tests/table_dump.golden");
    Ok(())
}
