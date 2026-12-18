// The README is the crate's front page on crates.io and on docs.rs alike, and
// its examples compile as doctests when the default features are enabled, so
// neither copy can drift from the API.
#![cfg_attr(
    all(feature = "forwarder", feature = "receiver"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "forwarder", feature = "receiver")),
    doc = "Embeddable compression-first HTTP dictionary codec, receiver, and forwarder."
)]

#[cfg(feature = "forwarder")]
pub mod ack;
#[cfg(feature = "receiver")]
pub mod body;
#[cfg(feature = "forwarder")]
pub mod clock;
#[cfg(feature = "forwarder")]
pub mod config;
pub mod dict;
#[cfg(feature = "forwarder")]
pub mod flights;
#[cfg(feature = "forwarder")]
pub mod forwarder;
#[cfg(feature = "receiver")]
pub mod origin;
#[cfg(feature = "forwarder")]
pub mod pool;
#[cfg(feature = "receiver")]
pub mod receiver;
#[cfg(feature = "receiver")]
pub mod relay;
#[cfg(feature = "forwarder")]
pub mod router;
#[cfg(feature = "forwarder")]
pub mod server;
#[cfg(feature = "forwarder")]
mod tcp_info;
#[cfg(feature = "forwarder")]
pub mod telemetry;
#[cfg(feature = "forwarder")]
pub mod time;
#[cfg(feature = "forwarder")]
pub mod usage;

#[cfg(feature = "forwarder")]
pub use config::{
    CodingPreference, DictionaryPreference, ForwarderConfig, RouteTimeouts, TimeoutConfig,
};
#[cfg(feature = "forwarder")]
pub use forwarder::Forwarder;
#[cfg(feature = "receiver")]
pub use receiver::{Receiver, ReceiverConfig};
#[cfg(feature = "forwarder")]
pub use router::Router;
#[cfg(feature = "forwarder")]
pub use telemetry::{Event, EventSink, Telemetry};
