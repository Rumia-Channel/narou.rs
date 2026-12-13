//! Incoming-request disconnect notification shared by streaming and transfer
//! handlers. The runtime does not cancel an already-running Rust future by
//! itself; `enable_request_signal` only exposes the AbortSignal. Handlers must
//! race or poll this future and drop their work so isolate-local admissions
//! (notably `MemoryPermit`) are released.

use futures::FutureExt;

/// One client's disconnect reaches the Worker only through the request's own
/// abort signal. One listener settles one promise; dropping this guard removes
/// that listener again.
pub(crate) struct DisconnectSignal {
    signal: worker::web_sys::AbortSignal,
    listener: js_sys::Function,
    pub(crate) future: futures::future::Shared<wasm_bindgen_futures::JsFuture>,
}

impl Drop for DisconnectSignal {
    fn drop(&mut self) {
        let _ = self.signal.remove_event_listener_with_callback("abort", &self.listener);
    }
}

pub(crate) fn disconnect_signal(req: &worker::Request) -> worker::Result<DisconnectSignal> {
    let signal = req.inner().signal();
    let mut listener = None;
    let aborted = js_sys::Promise::new(&mut |resolve, _reject| {
        listener = Some(resolve);
    });
    let listener = listener.expect("Promise executor runs synchronously");
    signal.add_event_listener_with_callback("abort", &listener)?;
    if signal.aborted() {
        listener.call0(&wasm_bindgen::JsValue::UNDEFINED)?;
    }
    Ok(DisconnectSignal { signal, listener, future: wasm_bindgen_futures::JsFuture::from(aborted).shared() })
}
