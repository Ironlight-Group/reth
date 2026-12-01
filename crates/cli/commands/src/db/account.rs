//! Account selection shared by the commands that read an account's words.

use alloy_primitives::Address;
use clap::Args;
use reth_primitives_traits::{account_key, AccountKey};

/// Selects an account by address or by raw account id.
#[derive(Args, Debug, Clone, Copy)]
#[group(required = true, multiple = false)]
pub struct AccountArgs {
    /// The account address. Its id is the last 4 address bytes.
    address: Option<Address>,

    /// Raw account id (decimal or 0x-prefixed hex), e.g. for system accounts
    #[arg(long, value_parser = parse_u32)]
    id: Option<AccountKey>,
}

impl AccountArgs {
    /// Returns the selected account.
    pub fn account(self) -> AccountRef {
        AccountRef::new(self.address, self.id).expect("clap requires an address or an id")
    }
}

/// An account named by address or by its id alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountRef {
    /// An address, whose id is derived with [`account_key`].
    Address(Address),
    /// A raw account id with no known address.
    Id(AccountKey),
}

impl AccountRef {
    /// The account named by `address`, else by `id`, if either is given.
    pub const fn new(address: Option<Address>, id: Option<AccountKey>) -> Option<Self> {
        match (address, id) {
            (Some(address), _) => Some(Self::Address(address)),
            (None, Some(id)) => Some(Self::Id(id)),
            (None, None) => None,
        }
    }

    /// The id that keys the account's words.
    pub const fn id(self) -> AccountKey {
        match self {
            Self::Address(address) => account_key(&address),
            Self::Id(id) => id,
        }
    }

    /// The address, when the account was named by one.
    pub const fn address(self) -> Option<Address> {
        match self {
            Self::Address(address) => Some(address),
            Self::Id(_) => None,
        }
    }
}

impl std::fmt::Display for AccountRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let id = self.id();
        match self {
            Self::Address(address) => write!(f, "{address} (id {id} / {id:#010x})"),
            Self::Id(_) => write!(f, "id {id} / {id:#010x}"),
        }
    }
}

/// Parses a `u32` given in decimal or `0x`-prefixed hex. Surrounding JSON quotes are ignored.
pub fn parse_u32(value: &str) -> eyre::Result<u32> {
    let value = value.trim_matches('"');
    match value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => value.parse(),
    }
    .map_err(|e| eyre::eyre!("invalid u32 {value:?}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::address;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        account: AccountArgs,
    }

    fn parse(args: &[&str]) -> Result<AccountRef, clap::Error> {
        Cli::try_parse_from(std::iter::once("cmd").chain(args.iter().copied()))
            .map(|cli| cli.account.account())
    }

    #[test]
    fn address_and_id_name_the_same_account() {
        let by_address = parse(&["0x00000000000000000000000000000000deadbeef"]).unwrap();
        assert_eq!(
            by_address.address(),
            Some(address!("0x00000000000000000000000000000000deadbeef"))
        );
        for id in ["3735928559", "0xdeadbeef", "0xDEADBEEF"] {
            assert_eq!(parse(&["--id", id]).unwrap().id(), by_address.id());
        }
        assert_eq!(by_address.id(), 0xdeadbeef);
    }

    #[test]
    fn needs_exactly_one_of_address_or_id() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["0x00000000000000000000000000000000deadbeef", "--id", "1"]).is_err());
        assert!(parse(&["--id", "0x1_0000_0000"]).is_err());
        assert!(parse(&["--id", "4294967296"]).is_err());
    }

    #[test]
    fn parses_decimal_hex_and_json_quoted() {
        assert_eq!(parse_u32("7").unwrap(), 7);
        assert_eq!(parse_u32("0x07").unwrap(), 7);
        assert_eq!(parse_u32("\"0xff\"").unwrap(), 255);
        assert!(parse_u32("-1").is_err());
    }
}
