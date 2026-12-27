//! Formally verified, SHA-256 certified Fang kernels generated from `fang/*.fg`
//! via `fang bindgen --lang rust --safe`.

#![forbid(unsafe_code)]
#![allow(clippy::all, dead_code, unused_variables)]

pub mod calendar;
pub mod cd_ecc;
pub mod crypto_magic;
pub mod scsi_sense;
pub mod scsi_transport_core;

pub use scsi_transport_core::*;
