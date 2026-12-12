//! Print the `xslms1:v:` message for a vault made from cosigners' recovery phrases, as Scruple's
//! pairing would make it. The devnet test uses it to set up a vault.
//!
//!   cargo run --example vault_message -- <network> <threshold> <pool size> <phrase>...

use electuary_xsl::keys::MasterSeed;
use electuary_xsl::params::Network;
use electuary_xsl::vault::{Cosigner, CosignerRole, Vault};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [network, threshold, pool, phrases @ ..] = args.as_slice() else {
        eprintln!("usage: vault_message <network> <threshold> <pool size> <phrase>...");
        std::process::exit(2);
    };
    let network = Network::from_name(network).expect("network");
    let account = 1;
    let pool: u32 = pool.parse().expect("pool size");
    let cosigners = phrases
        .iter()
        .enumerate()
        .map(|(n, phrase)| {
            let seed = MasterSeed::from_phrase(phrase).expect("phrase");
            Cosigner {
                role: CosignerRole::Desktop,
                label: format!("cosigner {}", n + 1),
                pool: (0..pool)
                    .map(|i| seed.vault_key_at(account, i).pubkey)
                    .collect(),
                reserve: Vec::new(),
            }
        })
        .collect();
    let vault = Vault::new(
        "Devnet".into(),
        threshold.parse().expect("threshold"),
        account,
        cosigners,
    )
    .expect("vault");
    println!("{}", vault.to_xslms(network, [1; 8]));
}
