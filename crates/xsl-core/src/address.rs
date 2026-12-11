//! Scruple addresses: Bech32m (`xsl1...`, `txsl1...`, `dxsl1...`) and the legacy hex form
//! (`xsl1:<64 hex>`).

use crate::params::Network;
use crate::types::{ADDR_VERSION_V1, ADDR_VERSION_V2};
use crate::Hash32;

const BECH32M_CONST: u32 = 0x2bc8_30a3;
const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// A parsed address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    /// The network a Bech32m address names; `None` for the legacy hex form, which names none.
    pub network: Option<Network>,
    /// Address version.
    pub version: u8,
    /// Address hash.
    pub hash: Hash32,
}

fn polymod(values: &[u8]) -> u32 {
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    let mut chk: u32 = 1;
    for &v in values {
        let top = chk >> 25;
        chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(v);
        for (i, g) in GEN.iter().enumerate() {
            if (top >> i) & 1 != 0 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut out: Vec<u8> = hrp.bytes().map(|b| b >> 5).collect();
    out.push(0);
    out.extend(hrp.bytes().map(|b| b & 31));
    out
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Result<Vec<u8>, String> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let maxv = (1u32 << to) - 1;
    let mut out = Vec::new();
    for &value in data {
        let v = u32::from(value);
        if v >> from != 0 {
            return Err("invalid base32 value".into());
        }
        acc = (acc << from) | v;
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return Err("non-zero padding in Bech32m address".into());
    }
    Ok(out)
}

/// Format an address in Bech32m for `network`.
pub fn format_address(network: Network, version: u8, hash: &Hash32) -> String {
    let hrp = network.address_hrp();
    let mut data = vec![version & 31];
    data.extend(convert_bits(hash, 8, 5, true).expect("bytes convert"));
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&data);
    values.extend_from_slice(&[0u8; 6]);
    let pm = polymod(&values) ^ BECH32M_CONST;
    data.extend((0..6).map(|i| ((pm >> (5 * (5 - i))) & 31) as u8));
    let mut out = format!("{hrp}1");
    out.extend(data.iter().map(|&d| CHARSET[usize::from(d)] as char));
    out
}

fn supported(version: u8) -> Result<u8, String> {
    if version == ADDR_VERSION_V1 || version == ADDR_VERSION_V2 {
        Ok(version)
    } else {
        Err(format!("unsupported address version {version}"))
    }
}

fn parse_bech32m(s: &str) -> Result<Address, String> {
    if s.bytes().any(|b| b.is_ascii_lowercase()) && s.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err("address mixes uppercase and lowercase".into());
    }
    if s.bytes().any(|b| !(33..=126).contains(&b)) {
        return Err("address contains invalid characters".into());
    }
    let lower = s.to_ascii_lowercase();
    let sep = lower
        .rfind('1')
        .ok_or("not a Scruple address (expected xsl1..., txsl1... or dxsl1...)")?;
    let (hrp, data) = (&lower[..sep], &lower[sep + 1..]);
    let network = [Network::Mainnet, Network::Testnet, Network::Devnet]
        .into_iter()
        .find(|n| n.address_hrp() == hrp)
        .ok_or_else(|| format!("unknown address prefix {hrp:?}"))?;
    if data.len() < 7 {
        return Err("address is too short".into());
    }
    let values = data
        .bytes()
        .map(|b| {
            CHARSET
                .iter()
                .position(|&c| c == b)
                .map(|p| p as u8)
                .ok_or_else(|| format!("invalid character {:?}", b as char))
        })
        .collect::<Result<Vec<u8>, String>>()?;
    let mut check = hrp_expand(hrp);
    check.extend_from_slice(&values);
    if polymod(&check) != BECH32M_CONST {
        return Err("invalid address checksum (possible typo)".into());
    }
    let payload = &values[..values.len() - 6];
    let version = supported(payload[0])?;
    let hash: Hash32 = convert_bits(&payload[1..], 5, 8, false)?
        .try_into()
        .map_err(|_| "address hash must be 32 bytes".to_string())?;
    Ok(Address {
        network: Some(network),
        version,
        hash,
    })
}

fn parse_legacy(s: &str) -> Result<Address, String> {
    let (prefix, hex_part) = s.split_once(':').ok_or("expected xsl<version>:<64 hex>")?;
    let ver = prefix
        .strip_prefix("xsl")
        .ok_or("address prefix must start with 'xsl'")?;
    if ver.is_empty() || !ver.bytes().all(|b| b.is_ascii_digit()) || ver.len() > 1 {
        return Err("invalid address version number".into());
    }
    let version = supported(ver.parse().map_err(|_| "invalid address version")?)?;
    if hex_part.len() != 64 {
        return Err("address hash must be 64 hex characters".into());
    }
    let mut hash = [0u8; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex_part[2 * i..2 * i + 2], 16)
            .map_err(|_| "invalid hex in address")?;
    }
    Ok(Address {
        network: None,
        version,
        hash,
    })
}

/// Parse an address and check that a Bech32m address belongs to `expected`.
pub fn parse_address(s: &str, expected: Network) -> Result<Address, String> {
    let s = s.trim();
    let addr = if s.contains(':') {
        parse_legacy(s)?
    } else {
        parse_bech32m(s)?
    };
    match addr.network {
        Some(n) if n != expected => Err(format!(
            "this is a {} address, but the wallet is on {}",
            n.name(),
            expected.name()
        )),
        _ => Ok(addr),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_catches_typos() {
        let hash = [0xab; 32];
        let s = format_address(Network::Mainnet, 1, &hash);
        assert!(s.starts_with("xsl1p"));
        let parsed = parse_address(&s, Network::Mainnet).unwrap();
        assert_eq!((parsed.version, parsed.hash), (1, hash));
        assert!(parse_address(&s.to_uppercase(), Network::Mainnet).is_ok());
        assert!(parse_address(&s, Network::Testnet).is_err());
        let mut typo = s.clone().into_bytes();
        let last = typo.len() - 1;
        typo[last] = if typo[last] == b'q' { b'p' } else { b'q' };
        assert!(parse_address(std::str::from_utf8(&typo).unwrap(), Network::Mainnet).is_err());
        let legacy = format!("xsl2:{}", "cd".repeat(32));
        let parsed = parse_address(&legacy, Network::Devnet).unwrap();
        assert_eq!((parsed.network, parsed.version), (None, 2));
    }
}
