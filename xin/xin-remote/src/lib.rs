//! Remote stores (D-47, D-48): the xin server, which serves a store over HTTP and signs
//! the claims it hands out, and its client, with batched lookups, trusted keys and down
//! marks.

pub mod client;
pub mod mux;
pub mod proto;
pub mod push;
pub mod server;
pub mod sign;
pub mod wire;

pub use client::{FetchError, Fetched, Hit, Lookup, Remote, default_marks_dir};
pub use proto::ObjectInfo;
pub use push::{PushError, PushJob, Pushed};
pub use server::{Server, ServerError};
pub use sign::{KeyError, PublicKey, SecretKey, Signature};
