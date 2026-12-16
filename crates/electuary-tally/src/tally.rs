//! The counting and the limits, kept apart from the network so they can be tested.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;

use electuary_client::WalletState;
use electuary_xsl::types::Transaction;
use electuary_xsl::Hash32;

/// What one address has been given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Grains received, confirmed, leaving out what the address paid itself.
    pub received: u64,
    /// Transactions that paid it.
    pub gifts: u32,
    /// When the newest of them was mined, in Unix seconds.
    pub latest: Option<u64>,
}

/// The totals of every watched address that a sync has finished looking for.
///
/// Every confirmed payment to an address counts, except outputs of a transaction that also
/// spends from it. Those are its change, or the owner moving coins around: counting them would
/// let the same coins be sent round again and again to push the total up.
pub fn tallies(state: &WalletState) -> HashMap<Hash32, Tally> {
    let mut out: HashMap<Hash32, Tally> = state
        .watching
        .iter()
        .filter(|w| w.searched)
        .map(|w| (w.addr_hash, Tally::default()))
        .collect();
    for wtx in &state.txs {
        let Ok(tx) = Transaction::from_bytes(&wtx.raw) else {
            continue;
        };
        let spenders: HashSet<Hash32> = tx.auth.iter().map(|a| a.addr_hash()).collect();
        let mut paid: HashMap<Hash32, u64> = HashMap::new();
        for o in &tx.outputs {
            if out.contains_key(&o.addr_hash) && !spenders.contains(&o.addr_hash) {
                *paid.entry(o.addr_hash).or_default() += o.amount;
            }
        }
        for (addr, amount) in paid {
            let t = out.get_mut(&addr).expect("only watched addresses are paid");
            t.received = t.received.saturating_add(amount);
            t.gifts += 1;
            t.latest = t.latest.max(wtx.time);
        }
    }
    out
}

/// How many new addresses the service takes on.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Addresses it watches at most.
    pub max_addresses: usize,
    /// New addresses an hour, from everyone.
    pub per_hour: usize,
    /// New addresses an hour from one client.
    pub per_hour_per_client: usize,
}

/// Why a new address wasn't taken on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The service watches as many addresses as it's allowed.
    Full,
    /// Too many new addresses lately; try again in this many seconds.
    Busy(u64),
}

/// The new addresses of the last hour, for [`Limits`].
#[derive(Debug, Default)]
pub struct Admissions {
    recent: VecDeque<(u64, String)>,
}

const HOUR: u64 = 3600;
const DAY: u64 = 86_400;

impl Admissions {
    /// Take on one more address for `client` at `now`, if the limits allow. `asked` holds every
    /// watched address and when it was last asked about. When the service is full, returns the
    /// address to stop watching to make room.
    pub fn admit(
        &mut self,
        now: u64,
        client: &str,
        limits: &Limits,
        asked: &HashMap<Hash32, u64>,
        tallies: &HashMap<Hash32, Tally>,
    ) -> Result<Option<Hash32>, Refusal> {
        while self.recent.front().is_some_and(|(t, _)| *t + HOUR <= now) {
            self.recent.pop_front();
        }
        // Room is found before the hourly limits are checked, but only taken once they pass, so
        // a client that's refused can't push anyone else out.
        let replace = if asked.len() >= limits.max_addresses {
            Some(make_room(asked, tallies, now).ok_or(Refusal::Full)?)
        } else {
            None
        };
        let retry = |oldest: u64| (oldest + HOUR).saturating_sub(now).max(1);
        if self.recent.len() >= limits.per_hour {
            return Err(Refusal::Busy(retry(self.recent[0].0)));
        }
        let mine: Vec<u64> = self
            .recent
            .iter()
            .filter(|(_, c)| c == client)
            .map(|(t, _)| *t)
            .collect();
        if mine.len() >= limits.per_hour_per_client {
            return Err(Refusal::Busy(retry(mine[0])));
        }
        self.recent.push_back((now, client.to_string()));
        Ok(replace)
    }
}

/// The address to stop watching when the service is full: of those that have been counted and
/// never paid, the one asked about longest ago, if that was over a day ago. Anyone can make up
/// addresses by the thousand, but only a paid one costs anything, so paid ones are never dropped,
/// and a made-up one can't push out a real widget that's being looked at.
fn make_room(
    asked: &HashMap<Hash32, u64>,
    tallies: &HashMap<Hash32, Tally>,
    now: u64,
) -> Option<Hash32> {
    asked
        .iter()
        .filter(|(h, &t)| t + DAY <= now && tallies.get(*h).is_some_and(|x| x.gifts == 0))
        .min_by_key(|(_, &t)| t)
        .map(|(h, _)| *h)
}

/// Requests from each client in the current minute, to stop any one asking too often.
#[derive(Debug, Default)]
pub struct RequestLimiter {
    minute: u64,
    counts: HashMap<String, u32>,
}

impl RequestLimiter {
    /// Count a request from `client` at `now`. Returns the seconds to wait if it's one too many.
    pub fn check(&mut self, now: u64, client: &str, per_minute: u32) -> Result<(), u64> {
        if now / 60 != self.minute {
            self.minute = now / 60;
            self.counts.clear();
        }
        let n = self.counts.entry(client.to_string()).or_default();
        if *n >= per_minute {
            return Err(60 - now % 60);
        }
        *n += 1;
        Ok(())
    }
}

/// Who a request is from, for the limits: its IP address, or for IPv6 its /64 network, since
/// one machine usually has a whole /64 to choose from.
pub fn client_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
    }
}

/// Watched addresses nobody has asked about since `now - max_age`, to stop watching.
pub fn stale(last_asked: &HashMap<Hash32, u64>, now: u64, max_age: u64) -> Vec<Hash32> {
    last_asked
        .iter()
        .filter(|(_, &t)| t + max_age < now)
        .map(|(h, _)| *h)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use electuary_client::state::WalletTx;
    use electuary_xsl::params::Network;
    use electuary_xsl::types::{address_hash_v1, OutPoint, Output, TxAuth, PK_LEN, SIG_LEN};

    /// The donation address and someone else's, each a key's address so it can spend.
    const DONATIONS_KEY: [u8; PK_LEN] = [0x11; PK_LEN];
    const OTHER_KEY: [u8; PK_LEN] = [0x22; PK_LEN];

    fn donations() -> Hash32 {
        address_hash_v1(&DONATIONS_KEY)
    }

    fn other() -> Hash32 {
        address_hash_v1(&OTHER_KEY)
    }

    fn spend(pubkey: [u8; PK_LEN]) -> TxAuth {
        TxAuth::SingleSig {
            pubkey,
            sig: [0; SIG_LEN],
        }
    }

    fn output(addr_hash: Hash32, amount: u64) -> Output {
        Output {
            addr_version: 1,
            addr_hash,
            amount,
        }
    }

    /// A transaction paying `outputs`, spending from the keys in `from`.
    fn tx(from: &[[u8; PK_LEN]], outputs: Vec<Output>) -> Transaction {
        Transaction {
            coinbase_height: None,
            inputs: vec![OutPoint {
                height: 1,
                tx_index: 0,
                out_index: 0,
            }],
            outputs,
            auth: from.iter().copied().map(spend).collect(),
        }
    }

    fn state_with(txs: Vec<(u64, Transaction)>) -> WalletState {
        let mut state = WalletState::new(Network::Devnet);
        state.watch(donations());
        state.watching[0].searched = true;
        state.txs = txs
            .into_iter()
            .enumerate()
            .map(|(i, (time, tx))| WalletTx {
                height: 10 + i as u64,
                tx_index: 1,
                time: Some(time),
                raw: tx.to_bytes(),
            })
            .collect();
        state
    }

    #[test]
    fn counts_gifts_and_skips_what_the_address_pays_itself() {
        let state = state_with(vec![
            // A gift, with the giver's change.
            (
                100,
                tx(
                    &[OTHER_KEY],
                    vec![output(donations(), 500), output(other(), 7)],
                ),
            ),
            // One gift paying the address twice counts once.
            (
                200,
                tx(
                    &[OTHER_KEY],
                    vec![output(donations(), 20), output(donations(), 30)],
                ),
            ),
            // The owner spends some, with change back to the address: not a gift.
            (
                300,
                tx(
                    &[DONATIONS_KEY],
                    vec![output(other(), 400), output(donations(), 90)],
                ),
            ),
            // A payment elsewhere that only spends from the address.
            (400, tx(&[DONATIONS_KEY], vec![output(other(), 10)])),
        ]);
        let t = tallies(&state)[&donations()];
        assert_eq!(
            t,
            Tally {
                received: 550,
                gifts: 2,
                latest: Some(200)
            }
        );
    }

    #[test]
    fn leaves_out_addresses_still_being_searched() {
        let mut state = state_with(vec![(100, tx(&[OTHER_KEY], vec![output(donations(), 5)]))]);
        state.watch(other());
        let all = tallies(&state);
        assert!(all.contains_key(&donations()));
        assert!(!all.contains_key(&other()));
        state.watching[0].searched = false;
        assert!(tallies(&state).is_empty());
    }

    #[test]
    fn limits_new_addresses() {
        let limits = Limits {
            max_addresses: 100,
            per_hour: 3,
            per_hour_per_client: 2,
        };
        let (asked, tallies) = (HashMap::new(), HashMap::new());
        let mut a = Admissions::default();
        assert_eq!(a.admit(1000, "x", &limits, &asked, &tallies), Ok(None));
        assert_eq!(a.admit(1010, "x", &limits, &asked, &tallies), Ok(None));
        // One client can't take more than its share...
        assert_eq!(
            a.admit(1020, "x", &limits, &asked, &tallies),
            Err(Refusal::Busy(3580))
        );
        assert_eq!(a.admit(1020, "y", &limits, &asked, &tallies), Ok(None));
        // ...nor everyone more than the hour's.
        assert_eq!(
            a.admit(1030, "z", &limits, &asked, &tallies),
            Err(Refusal::Busy(3570))
        );
        // An hour on, there's room again.
        assert_eq!(a.admit(4600, "z", &limits, &asked, &tallies), Ok(None));
    }

    #[test]
    fn when_full_only_an_unpaid_address_nobody_looks_at_makes_room() {
        let limits = Limits {
            max_addresses: 3,
            per_hour: 100,
            per_hour_per_client: 100,
        };
        let (paid, idle, fresh, counting) = ([1; 32], [2; 32], [3; 32], [4; 32]);
        let now = 10 * DAY;
        let gift = Tally {
            received: 5,
            gifts: 1,
            latest: Some(1),
        };
        let tallies = HashMap::from([
            (paid, gift),
            (idle, Tally::default()),
            (fresh, Tally::default()),
        ]);
        let mut a = Admissions::default();

        // The paid address is the oldest, but only the idle unpaid one goes.
        let asked = HashMap::from([(paid, 0), (idle, now - 2 * DAY), (fresh, now - 60)]);
        assert_eq!(a.admit(now, "x", &limits, &asked, &tallies), Ok(Some(idle)));

        // Nothing goes that was asked about today, or is still being counted.
        let asked = HashMap::from([(paid, 0), (fresh, now - 60), (counting, 0)]);
        assert_eq!(
            a.admit(now, "x", &limits, &asked, &tallies),
            Err(Refusal::Full)
        );

        // A client over its limit can't push anyone out.
        let limits = Limits {
            per_hour_per_client: 1,
            ..limits
        };
        let asked = HashMap::from([(paid, 0), (idle, now - 2 * DAY), (fresh, now - 60)]);
        assert_eq!(a.admit(now, "y", &limits, &asked, &tallies), Ok(Some(idle)));
        assert!(matches!(
            a.admit(now, "y", &limits, &asked, &tallies),
            Err(Refusal::Busy(_))
        ));
    }

    #[test]
    fn limits_requests_per_client_each_minute() {
        let mut l = RequestLimiter::default();
        assert_eq!(l.check(120, "a", 2), Ok(()));
        assert_eq!(l.check(125, "a", 2), Ok(()));
        assert_eq!(l.check(130, "a", 2), Err(50));
        assert_eq!(l.check(130, "b", 2), Ok(()));
        assert_eq!(l.check(180, "a", 2), Ok(()));
    }

    #[test]
    fn groups_ipv6_clients_by_network() {
        let key = |s: &str| client_key(s.parse().unwrap());
        assert_eq!(key("203.0.113.9"), "203.0.113.9");
        assert_eq!(key("::ffff:203.0.113.9"), "203.0.113.9");
        assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2:bbbb::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }

    #[test]
    fn forgets_addresses_nobody_asks_about() {
        let asked = HashMap::from([(donations(), 1000), (other(), 5000)]);
        assert_eq!(stale(&asked, 6000, 4500), vec![donations()]);
    }
}
