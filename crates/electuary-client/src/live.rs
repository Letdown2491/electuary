//! Following a server's live stream, so an open wallet shows payments within seconds.

use std::collections::HashSet;
use std::time::Duration;

use electuary_protocol::StreamMessage;
use electuary_xsl::types::Transaction;
use rand_core::RngCore;

use crate::state::WalletState;
use crate::sync::{alert_concerns, match_batch, BatchMatch};
use crate::Error;

/// What a message on the live stream means for the wallet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// Nothing.
    Nothing,
    /// The wallet changed: save it, and show the new balance.
    Changed,
    /// Sync after this long. The delay is random, so that the wallet's requests don't line up
    /// with the message that prompted them. One sync covers every message before it.
    SyncIn(Duration),
    /// Something the user should hear about now.
    Warning(String),
}

/// A random time between `min` and `max` seconds.
fn delay(min: u64, max: u64, rng: &mut impl RngCore) -> Live {
    let ms = min * 1000 + u64::from(rng.next_u32()) % ((max - min) * 1000 + 1);
    Live::SyncIn(Duration::from_millis(ms))
}

/// Take in a message from a server's `/v1/stream`.
pub fn on_message(
    state: &mut WalletState,
    message: &StreamMessage,
    rng: &mut impl RngCore,
) -> Result<Live, Error> {
    Ok(match message {
        // Every wallet syncs on a new block, so doing it says nothing about this one.
        StreamMessage::Block { .. } | StreamMessage::Reorg { .. } => delay(1, 5, rng),
        // Sent on connecting. Only worth a sync if blocks came while nothing was listening.
        StreamMessage::Welcome(status) => {
            if state.block_hashes.last() == Some(&status.tip.block_hash) {
                Live::Nothing
            } else {
                delay(1, 5, rng)
            }
        }
        StreamMessage::Mempool(batch) => match match_batch(state, batch)? {
            BatchMatch::Nothing => Live::Nothing,
            BatchMatch::Fetch => delay(2, 10, rng),
            BatchMatch::Found(txs) => {
                let known: HashSet<&Vec<u8>> = state
                    .unconfirmed
                    .iter()
                    .chain(state.pending.iter().map(|p| &p.raw))
                    .chain(state.txs.iter().map(|t| &t.raw))
                    .collect();
                let new: Vec<Vec<u8>> = txs.into_iter().filter(|t| !known.contains(t)).collect();
                if new.is_empty() {
                    Live::Nothing
                } else {
                    state.unconfirmed.extend(new);
                    Live::Changed
                }
            }
        },
        StreamMessage::Evict(txids) => {
            let before = state.unconfirmed.len();
            state.unconfirmed.retain(|raw| {
                Transaction::from_bytes(raw).is_ok_and(|t| !txids.contains(&t.txid()))
            });
            if state.unconfirmed.len() == before {
                Live::Nothing
            } else {
                Live::Changed
            }
        }
        StreamMessage::DsProofAlert(alert) => {
            alert_concerns(state, alert).map_or(Live::Nothing, Live::Warning)
        }
        _ => Live::Nothing,
    })
}
