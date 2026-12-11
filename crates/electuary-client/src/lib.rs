//! Private light-wallet client for Scruple.
//!
//! The wallet never tells a server which addresses it owns. It syncs and checks headers,
//! matches compact block filters on the device, downloads whole blocks when a filter matches,
//! compares several servers to catch one that lies, and builds and signs transactions locally.
