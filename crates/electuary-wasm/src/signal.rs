//! `AbortSignal`s: the app's, which stop the library's work, and the library's own, which tell the
//! app's server code to stop.

use std::future::Future;

use futures_util::future::{select, Either};
use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(module = "/src/signal.js")]
extern "C" {
    #[wasm_bindgen(js_name = watchAbort)]
    fn watch_abort(signal: &JsValue) -> JsValue;
    #[wasm_bindgen(js_name = newController)]
    fn new_controller() -> JsValue;
}

fn field(object: &JsValue, name: &str) -> JsValue {
    Reflect::get(object, &name.into()).unwrap_or(JsValue::UNDEFINED)
}

/// Call `object.name()`, if it has one.
fn call_method(object: &JsValue, name: &str) {
    if let Ok(f) = field(object, name).dyn_into::<Function>() {
        let _ = f.call0(object);
    }
}

/// Run `work`, giving up on it if `signal` (an `AbortSignal`) is aborted first.
pub(crate) async fn abortable(
    signal: Option<JsValue>,
    work: impl Future<Output = Result<JsValue, JsValue>> + 'static,
) -> Result<JsValue, JsValue> {
    let Some(signal) = signal.filter(|s| !s.is_undefined() && !s.is_null()) else {
        return work.await;
    };
    let watch = watch_abort(&signal);
    let aborted = JsFuture::from(Promise::from(field(&watch, "aborted")));
    let result = match select(Box::pin(work), aborted).await {
        Either::Left((done, _)) => done,
        // Dropping the work hangs up its requests.
        Either::Right((reason, _)) => Err(reason.err().unwrap_or(JsValue::UNDEFINED)),
    };
    call_method(&watch, "stop");
    result
}

/// An `AbortController` for a call the library makes to the app's code. Dropping it aborts the
/// call, since the library has stopped waiting for it, unless [`Controller::finished`] was called.
pub(crate) struct Controller(Option<JsValue>);

impl Controller {
    pub(crate) fn new() -> Self {
        Self(Some(new_controller()))
    }

    pub(crate) fn signal(&self) -> JsValue {
        self.0
            .as_ref()
            .map_or(JsValue::UNDEFINED, |c| field(c, "signal"))
    }

    /// The call finished, so there's nothing to stop.
    pub(crate) fn finished(mut self) {
        self.0 = None;
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(controller) = &self.0 {
            call_method(controller, "abort");
        }
    }
}
