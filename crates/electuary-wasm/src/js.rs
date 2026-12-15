//! JavaScript values standing in for the shared code's `Server` and `ProgressListener`.
//!
//! Those traits ask for values that can move between threads, as Android's can. WebAssembly in a
//! browser runs on one thread, so `SendWrapper` vouches for JavaScript values instead, and would
//! panic rather than let one be touched from another thread.

use std::sync::Arc;

use electuary_mobile as m;
use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
use send_wrapper::SendWrapper;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::to_js;

/// Any object with `label()`, `get(path)` and `post(path, body)`, such as an [`HttpServer`].
///
/// [`HttpServer`]: crate::HttpServer
pub(crate) struct JsServer {
    object: SendWrapper<JsValue>,
    label: String,
}

fn method(object: &JsValue, name: &str) -> Result<Function, JsValue> {
    Reflect::get(object, &name.into())?
        .dyn_into::<Function>()
        .map_err(|_| js_sys::TypeError::new(&format!("a server needs a {name}() method")).into())
}

impl JsServer {
    fn new(object: JsValue) -> Result<Self, JsValue> {
        method(&object, "get")?;
        method(&object, "post")?;
        let label = method(&object, "label")?.call0(&object)?;
        let label = label
            .as_string()
            .ok_or_else(|| js_sys::TypeError::new("a server's label() must return a string"))?;
        Ok(Self {
            object: SendWrapper::new(object),
            label,
        })
    }
}

/// Read a list of servers.
pub(crate) fn servers(list: &JsValue) -> Result<Vec<Arc<dyn m::Server>>, JsValue> {
    if !Array::is_array(list) {
        return Err(js_sys::TypeError::new("servers must be an array").into());
    }
    Array::from(list)
        .iter()
        .map(|s| Ok(Arc::new(JsServer::new(s)?) as Arc<dyn m::Server>))
        .collect()
}

pub(crate) fn server(object: JsValue) -> Result<Arc<dyn m::Server>, JsValue> {
    Ok(Arc::new(JsServer::new(object)?))
}

/// What a server object threw, as the shared code's error. `refused: true` means the server
/// answered and said no.
fn server_error(e: JsValue) -> m::ServerError {
    let field = |name: &str| Reflect::get(&e, &name.into()).unwrap_or(JsValue::UNDEFINED);
    let reason = field("message")
        .as_string()
        .or_else(|| e.as_string())
        .unwrap_or_else(|| "the server object failed".into());
    if field("refused").as_bool() == Some(true) {
        m::ServerError::Refused { reason }
    } else {
        m::ServerError::Failed { reason }
    }
}

/// Aborts its controller when dropped: the library has stopped waiting for the call.
struct StopWaiting(Option<JsValue>);

impl StopWaiting {
    /// The call finished, so there's nothing to stop.
    fn finished(mut self) {
        self.0 = None;
    }
}

impl Drop for StopWaiting {
    fn drop(&mut self) {
        let Some(controller) = &self.0 else { return };
        if let Ok(abort) =
            Reflect::get(controller, &"abort".into()).and_then(|f| f.dyn_into::<Function>())
        {
            let _ = abort.call0(controller);
        }
    }
}

async fn call(object: JsValue, name: &str, args: Array) -> Result<Vec<u8>, m::ServerError> {
    let f = method(&object, name).map_err(server_error)?;
    // The last argument: a signal the app's code can use to stop when the library stops waiting.
    let controller = crate::http::new_controller();
    args.push(&Reflect::get(&controller, &"signal".into()).unwrap_or(JsValue::UNDEFINED));
    let controller = StopWaiting(Some(controller));
    let answer = f.apply(&object, &args).map_err(server_error)?;
    let answer = JsFuture::from(Promise::resolve(&answer)).await;
    controller.finished();
    let answer = answer.map_err(server_error)?;
    if answer.is_instance_of::<Uint8Array>() || answer.is_instance_of::<js_sys::ArrayBuffer>() {
        Ok(Uint8Array::new(&answer).to_vec())
    } else {
        Err(m::ServerError::Failed {
            reason: format!("{name}() must give a Uint8Array"),
        })
    }
}

#[async_trait::async_trait]
impl m::Server for JsServer {
    fn label(&self) -> String {
        self.label.clone()
    }

    async fn get(&self, path: String) -> Result<Vec<u8>, m::ServerError> {
        let object = (*self.object).clone();
        SendWrapper::new(call(object, "get", Array::of1(&path.into()))).await
    }

    async fn post(&self, path: String, body: Vec<u8>) -> Result<Vec<u8>, m::ServerError> {
        let object = (*self.object).clone();
        let body = Uint8Array::from(body.as_slice());
        SendWrapper::new(call(object, "post", Array::of2(&path.into(), &body))).await
    }
}

/// A function called with each [`m::Progress`].
struct JsListener(SendWrapper<Function>);

impl m::ProgressListener for JsListener {
    fn on_progress(&self, progress: m::Progress) {
        // The listener mustn't stop the work, so what it throws is ignored.
        let _ = self.0.call1(&JsValue::NULL, &to_js(&progress));
    }
}

pub(crate) fn listener(f: Option<Function>) -> Option<Arc<dyn m::ProgressListener>> {
    f.map(|f| Arc::new(JsListener(SendWrapper::new(f))) as Arc<dyn m::ProgressListener>)
}
