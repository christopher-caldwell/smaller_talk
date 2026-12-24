//! The opt-in, read-only HTTPS service for a paired phone. Off until [`Mobile::start`], and
//! every route that returns chat content requires a device the Mac owner approved.
mod access;
mod controller;
mod markdown;
mod routes;
mod server;
mod setup;
mod stream;

pub use access::{Access, AccessError, Clock, Device, PairOutcome, system_clock};
pub use controller::{Config, Mobile, StartError, Status};
