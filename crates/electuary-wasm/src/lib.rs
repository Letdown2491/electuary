//! JavaScript bindings for [`electuary_client`], for browsers and browser extensions.
//!
//! The wallet itself is the same code as the Kotlin library's, from `electuary-mobile`; this
//! crate only carries it across to JavaScript, adds [`HttpServer`] over `fetch`, and encrypts
//! recovery phrases with a password. The rules an app has to follow are in `js/README.md`.

mod http;
mod js;
mod phrase;
mod signal;
mod wallet;

use electuary_mobile as m;
use js_sys::Promise;
use serde::de::DeserializeOwned;
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

pub use http::HttpServer;
pub use wallet::{FeeBump, Payment, Wallet};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = include_str!("types.d.ts");

/// A record as a plain JavaScript object, with `null` for anything missing.
pub(crate) fn to_js<T: Serialize>(value: &T) -> JsValue {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .expect("records are plain data within JavaScript's exact range")
}

fn from_js<T: DeserializeOwned>(value: JsValue, what: &str) -> Result<T, JsValue> {
    serde_wasm_bindgen::from_value(value)
        .map_err(|e| js_sys::TypeError::new(&format!("{what}: {e}")).into())
}

/// A [`m::WalletError`] as a JavaScript `Error` named `WalletError`, with a `kind`.
pub(crate) fn error(e: m::WalletError) -> JsValue {
    let kind = match &e {
        m::WalletError::BadPhrase(_) => "badPhrase",
        m::WalletError::WrongPhrase => "wrongPhrase",
        m::WalletError::Locked => "locked",
        m::WalletError::Busy => "busy",
        m::WalletError::Refused(_) => "refused",
        m::WalletError::Unsure(_) => "unsure",
        m::WalletError::Failed(_) => "failed",
    };
    let js = js_sys::Error::new(&e.to_string());
    js.set_name("WalletError");
    let _ = js_sys::Reflect::set(&js, &"kind".into(), &kind.into());
    js.into()
}

/// Largest whole number JavaScript holds exactly: 2^53 - 1.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// A whole number from JavaScript, such as an amount in grains.
pub(crate) fn int(n: f64, what: &str) -> Result<u64, JsValue> {
    whole(n, what, MAX_SAFE as u64, "2^53 - 1")
}

/// A whole number up to `max`, for a small Rust type such as a vault's threshold. Without the
/// check, JavaScript would wrap 258 around to 2.
pub(crate) fn int_up_to(n: f64, what: &str, max: u64) -> Result<u64, JsValue> {
    whole(n, what, max, &max.to_string())
}

fn whole(n: f64, what: &str, max: u64, max_text: &str) -> Result<u64, JsValue> {
    if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= max as f64 {
        Ok(n as u64)
    } else {
        Err(js_sys::RangeError::new(&format!(
            "{what} must be a whole number from 0 to {max_text}"
        ))
        .into())
    }
}

/// A whole number for JavaScript. Heights and amounts are far below 2^53.
pub(crate) fn number(n: u64) -> f64 {
    n as f64
}

pub(crate) fn network(value: JsValue) -> Result<m::Network, JsValue> {
    from_js(
        value,
        "network must be \"mainnet\", \"testnet\" or \"devnet\"",
    )
}

/// The main account when left out.
pub(crate) fn account(value: Option<JsValue>) -> Result<m::Account, JsValue> {
    match value {
        Some(v) if !v.is_undefined() && !v.is_null() => from_js(v, "account"),
        _ => Ok(m::Account::Main),
    }
}

pub(crate) fn amount(value: JsValue) -> Result<m::SendAmount, JsValue> {
    let a: m::SendAmount = from_js(value, "amount")?;
    if let m::SendAmount::Exact { grains } = a {
        int(grains as f64, "grains")?;
    }
    Ok(a)
}

/// Make a new 24-word recovery phrase, as UTF-8 bytes. Fill the array with zeros once it has been
/// shown and stored.
#[wasm_bindgen(js_name = newPhrase)]
pub fn new_phrase() -> Vec<u8> {
    m::new_phrase()
}

/// Check a device code (`xslsubA...`, a SIP-0003 sub-seed), given as UTF-8 bytes, and give its
/// number in the wallet that made it. Throws `badPhrase` if it's damaged, or is something else.
///
/// A device code gives a second device its own wallet, so that one phrase isn't used in two
/// places. It can spend that wallet's money, so protect and wipe it as you would a phrase.
#[wasm_bindgen(js_name = deviceCodeNumber)]
pub fn device_code_number(code: Vec<u8>) -> Result<u32, JsValue> {
    m::device_code_number(code).map_err(error)
}

/// The birthday to give a wallet made now, so it skips blocks that can't concern it. Show it with
/// the phrase: restoring with it is much faster.
#[wasm_bindgen(js_name = newWalletBirthday)]
pub fn new_wallet_birthday(
    #[wasm_bindgen(unchecked_param_type = "Network")] network_name: JsValue,
) -> Result<f64, JsValue> {
    Ok(number(m::new_wallet_birthday(network(network_name)?)))
}

/// The smallest amount, in grains, that a payment can send: nodes don't relay smaller ones, and
/// `preparePayment` refuses them. Check it while the amount is typed, before anything is unlocked.
#[wasm_bindgen(js_name = smallestPayment)]
pub fn smallest_payment() -> f64 {
    number(m::smallest_payment())
}

/// Check that `text` is an address on `network`, for example as someone types or scans it.
/// Throws a `WalletError` if it isn't.
#[wasm_bindgen(js_name = checkAddress, unchecked_return_type = "AddressInfo")]
pub fn check_address(
    text: String,
    #[wasm_bindgen(unchecked_param_type = "Network")] network_name: JsValue,
) -> Result<JsValue, JsValue> {
    m::check_address(text, network(network_name)?)
        .map(|a| to_js(&a))
        .map_err(error)
}

/// Ask servers for the going fee rates. The lowest answers win, up to 100 grains a byte, so that
/// one server can't talk users into paying too much.
#[wasm_bindgen(js_name = feeRates, unchecked_return_type = "Promise<FeeRates>")]
pub fn fee_rates(
    #[wasm_bindgen(unchecked_param_type = "Server[]")] servers: JsValue,
) -> Result<Promise, JsValue> {
    let servers = js::servers(&servers)?;
    Ok(future_to_promise(async move {
        m::fee_rates(servers)
            .await
            .map(|f| to_js(&f))
            .map_err(error)
    }))
}

/// Encrypt a recovery phrase with a password, for storing. It takes a second or two on purpose,
/// to slow down anyone guessing passwords. Gives text to store as it is.
#[wasm_bindgen(js_name = encryptPhrase)]
pub fn encrypt_phrase(phrase: Vec<u8>, password: String) -> Result<String, JsValue> {
    let phrase = zeroize::Zeroizing::new(phrase);
    let password = zeroize::Zeroizing::new(password);
    phrase::encrypt(&phrase, &password).map_err(|e| js_sys::Error::new(&e).into())
}

/// Decrypt what `encryptPhrase` gave. Throws if the password is wrong.
#[wasm_bindgen(js_name = decryptPhrase)]
pub fn decrypt_phrase(encrypted: String, password: String) -> Result<Vec<u8>, JsValue> {
    let password = zeroize::Zeroizing::new(password);
    phrase::decrypt(&encrypted, &password)
        .map(|p| p.to_vec())
        .map_err(|e| js_sys::Error::new(&e).into())
}
