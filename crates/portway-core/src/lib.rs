// The README is the crate's front page on crates.io and on docs.rs alike, and
// its examples compile as doctests, so neither copy can drift from the API.
#![doc = include_str!("../README.md")]

pub mod ack;
pub mod body;
pub mod clock;
pub mod config;
pub mod dict;
pub mod flights;
pub mod forwarder;
pub mod origin;
pub mod pool;
pub mod relay;
pub mod router;
pub mod server;
pub mod telemetry;
pub mod time;
pub mod usage;

pub use config::{
    CodingPreference, DictionaryPreference, ForwarderConfig, RouteTimeouts, TimeoutConfig,
};
pub use forwarder::Forwarder;
pub use router::Router;
pub use telemetry::{Event, EventSink, Telemetry};
pub mod receiver;
pub use receiver::{Receiver, ReceiverConfig};
