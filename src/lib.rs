//! key-gate lets apps on this computer use API keys without holding them.
//!
//! The real keys live in a store that only root writes and only key-gate's
//! own Linux user reads. Each app gets its own pass and sends its requests to
//! [`ADDRESS`] with the pass where the real key would go. The gateway checks
//! the pass and NordVPN, puts in the real key, sends the request to the
//! pass's service and relays the answer back unchanged.
//!
//! - `services`: each service's origin and where its key goes.
//! - `store`: the keys-and-passes file.
//! - `nordvpn`: whether NordVPN is connected.
//! - `gateway`: the service that listens on [`ADDRESS`].
//! - `cli`: the sudo command that changes keys and passes.

pub mod cli;
pub mod gateway;
pub mod nordvpn;
pub mod services;
pub mod store;

/// The one address key-gate listens on: loopback only, so only programs on
/// this computer can reach it.
pub const ADDRESS: &str = "127.0.0.1:3280";
