//! Devices, servers, buckets and containers, by what Windows or its programs have for them.

pub mod connected;
pub mod containers;
#[cfg(windows)]
pub mod dav;
#[cfg(windows)]
pub mod edited;
#[cfg(windows)]
pub mod lent;
#[cfg(windows)]
pub mod portable;
#[cfg(windows)]
pub mod s3;
#[cfg(windows)]
pub mod shells;
pub mod ssh;
