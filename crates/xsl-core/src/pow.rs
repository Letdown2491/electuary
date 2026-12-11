//! Difficulty: compact targets, work, and Scruple's LWMA retargeting, exactly as the `scruple`
//! crate computes them. RandomX itself isn't here; light wallets don't run it.

use crate::params::Network;
use crate::types::BlockHeader;

/// Blocks in the LWMA window.
pub const LWMA_WINDOW: usize = 60;
/// Target block time, in seconds.
pub const TARGET_BLOCK_TIME: u64 = 300;

/// An unsigned 256-bit integer, least significant limb first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct U256(pub [u64; 4]);

impl PartialOrd for U256 {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for U256 {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl U256 {
    /// Zero.
    pub const ZERO: Self = Self([0; 4]);
    /// One.
    pub const ONE: Self = Self([1, 0, 0, 0]);
    /// The largest value.
    pub const MAX: Self = Self([u64::MAX; 4]);

    /// True if zero.
    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }

    /// From 32 big-endian bytes.
    pub fn from_be_bytes(bytes: &[u8; 32]) -> Self {
        let mut limbs = [0u64; 4];
        for (i, limb) in limbs.iter_mut().enumerate() {
            let at = (3 - i) * 8;
            *limb = u64::from_be_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        }
        Self(limbs)
    }

    /// To 32 big-endian bytes.
    pub fn to_be_bytes(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, limb) in self.0.iter().enumerate() {
            let at = (3 - i) * 8;
            out[at..at + 8].copy_from_slice(&limb.to_be_bytes());
        }
        out
    }

    /// Addition that stops at [`U256::MAX`].
    pub fn saturating_add(self, rhs: Self) -> Self {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for (i, slot) in out.iter_mut().enumerate() {
            let sum = u128::from(self.0[i]) + u128::from(rhs.0[i]) + carry;
            *slot = sum as u64;
            carry = sum >> 64;
        }
        if carry > 0 {
            Self::MAX
        } else {
            Self(out)
        }
    }

    fn saturating_mul_u64(self, rhs: u64) -> Self {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for (i, slot) in out.iter_mut().enumerate() {
            let prod = u128::from(self.0[i]) * u128::from(rhs) + carry;
            *slot = prod as u64;
            carry = prod >> 64;
        }
        if carry > 0 {
            Self::MAX
        } else {
            Self(out)
        }
    }

    fn div_u64(self, rhs: u64) -> Self {
        let mut out = [0u64; 4];
        let mut rem = 0u128;
        for i in (0..4).rev() {
            let cur = (rem << 64) | u128::from(self.0[i]);
            out[i] = (cur / u128::from(rhs)) as u64;
            rem = cur % u128::from(rhs);
        }
        Self(out)
    }

    /// `self * mul / div` with a 320-bit intermediate, saturating at [`U256::MAX`].
    fn mul_div_u64(self, mul: u64, div: u64) -> Self {
        let mut prod = [0u64; 5];
        let mut carry = 0u128;
        for (i, slot) in prod.iter_mut().enumerate().take(4) {
            let p = u128::from(self.0[i]) * u128::from(mul) + carry;
            *slot = p as u64;
            carry = p >> 64;
        }
        prod[4] = carry as u64;
        let mut out = [0u64; 5];
        let mut rem = 0u128;
        for i in (0..5).rev() {
            let cur = (rem << 64) | u128::from(prod[i]);
            out[i] = (cur / u128::from(div)) as u64;
            rem = cur % u128::from(div);
        }
        if out[4] > 0 {
            Self::MAX
        } else {
            Self([out[0], out[1], out[2], out[3]])
        }
    }

    fn shl1(self) -> Self {
        let mut out = [0u64; 4];
        let mut carry = 0u64;
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = (self.0[i] << 1) | carry;
            carry = self.0[i] >> 63;
        }
        Self(out)
    }

    fn bit(&self, idx: usize) -> bool {
        (self.0[idx / 64] >> (idx % 64)) & 1 == 1
    }

    fn sub_checked(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; 4];
        let mut borrow = false;
        for (i, slot) in out.iter_mut().enumerate() {
            let (d1, b1) = self.0[i].overflowing_sub(rhs.0[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            *slot = d2;
            borrow = b1 || b2;
        }
        (!borrow).then_some(Self(out))
    }

    fn div_u256(self, rhs: Self) -> Self {
        if self < rhs {
            return Self::ZERO;
        }
        let mut q = Self::ZERO;
        let mut r = Self::ZERO;
        for i in (0..256).rev() {
            r = r.shl1();
            if self.bit(i) {
                r.0[0] |= 1;
            }
            if r >= rhs {
                r = r.sub_checked(rhs).expect("r >= rhs");
                q.0[i / 64] |= 1 << (i % 64);
            }
        }
        q
    }
}

/// Expand compact target bits. `None` if the encoding is invalid.
pub fn bits_to_target(bits: u32) -> Option<U256> {
    let exp = (bits >> 24) as usize;
    let mant = bits & 0x00ff_ffff;
    if exp == 0 || exp > 32 || mant == 0 || mant & 0x0080_0000 != 0 {
        return None;
    }
    let mut bytes = [0u8; 32];
    let start = 32 - exp;
    for (i, b) in [(mant >> 16) as u8, (mant >> 8) as u8, mant as u8]
        .into_iter()
        .enumerate()
    {
        if start + i < 32 {
            bytes[start + i] = b;
        }
    }
    let target = U256::from_be_bytes(&bytes);
    (!target.is_zero()).then_some(target)
}

/// Compress a target to compact bits.
pub fn target_to_bits(target: U256) -> u32 {
    let bytes = target.to_be_bytes();
    let Some(first) = bytes.iter().position(|&b| b != 0) else {
        return 0x0101_0000;
    };
    let mut exp = 32 - first;
    let mut mant: u32 = 0;
    for i in 0..3 {
        mant <<= 8;
        if first + i < 32 {
            mant |= u32::from(bytes[first + i]);
        }
    }
    if mant & 0x0080_0000 != 0 {
        mant >>= 8;
        exp += 1;
    }
    if exp > 32 {
        return 0x207f_ffff;
    }
    ((exp as u32) << 24) | (mant & 0x007f_ffff)
}

/// Expected hashes to meet a target, as Scruple counts chain work. `None` if `bits` is invalid.
pub fn work_from_bits(bits: u32) -> Option<U256> {
    let target = bits_to_target(bits)?;
    if target == U256::MAX {
        return Some(U256::ONE);
    }
    let num = U256::MAX.sub_checked(target).expect("target < MAX");
    Some(
        num.div_u256(target.saturating_add(U256::ONE))
            .saturating_add(U256::ONE),
    )
}

impl Network {
    /// The easiest target the network allows, as compact bits.
    pub fn max_target_bits(self) -> u32 {
        match self {
            Self::Mainnet => 0x1f7f_ffff,
            Self::Testnet | Self::Devnet => 0x207f_ffff,
        }
    }
}

/// The target bits the block after `recent` must carry. `recent` is up to the last 61 headers,
/// ending with the parent; Scruple passes fewer near genesis.
pub fn next_target_bits(network: Network, recent: &[BlockHeader]) -> u32 {
    if recent.len() < 2 {
        return network.genesis_block().header.target_bits;
    }
    let max_target = bits_to_target(network.max_target_bits()).expect("valid max target");
    let max_dt = TARGET_BLOCK_TIME * 6;
    let slice = if recent.len() > LWMA_WINDOW + 1 {
        &recent[recent.len() - (LWMA_WINDOW + 1)..]
    } else {
        recent
    };
    let n = (slice.len() - 1) as u64;

    let mut weighted: u64 = 0;
    let mut sum_work = U256::ZERO;
    let mut previous_ts = slice[0].timestamp;
    for (k, h) in slice.iter().enumerate().skip(1) {
        let this_ts = h.timestamp.max(previous_ts.saturating_add(1));
        let dt = (this_ts - previous_ts).clamp(1, max_dt);
        previous_ts = this_ts;
        weighted = weighted.saturating_add((k as u64).saturating_mul(dt));
        sum_work = sum_work.saturating_add(work_from_bits(h.target_bits).unwrap_or(U256::ONE));
    }
    let expected = TARGET_BLOCK_TIME.saturating_mul(n).saturating_mul(n + 1) / 2;
    let next_work = sum_work
        .div_u64(n)
        .mul_div_u64(expected.max(1), weighted.max(1));
    let raw = if next_work.is_zero() {
        max_target
    } else {
        U256::MAX.div_u256(next_work).max(U256::ONE)
    };
    let tip = bits_to_target(slice[slice.len() - 1].target_bits)
        .unwrap_or(max_target)
        .min(max_target);
    let min_step = tip.div_u64(2).max(U256::ONE).min(max_target);
    let max_step = tip.saturating_mul_u64(2).min(max_target).max(min_step);
    target_to_bits(raw.clamp(min_step, max_step).min(max_target))
}
