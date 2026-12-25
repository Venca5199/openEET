//! openeet: bridge between a cash register and the Czech EET 2.0 system
//! (zákon č. 180/2026 Sb., interface version 4.1).

pub mod bridge;
pub mod cert;
pub mod client;
pub mod config;
pub mod error;
pub mod message;
pub mod model;
pub mod quorion;
pub mod spool;
pub mod register;
pub mod response;
pub mod service;

pub use error::{Error, Result};
