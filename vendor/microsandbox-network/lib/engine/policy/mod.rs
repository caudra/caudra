#![doc = "Modified by Caudra to add the host-local dial floor."]

//! Network-policy evaluation implementation.

//--------------------------------------------------------------------------------------------------
// Exports
//--------------------------------------------------------------------------------------------------

pub mod destination;
pub mod handle;
pub(crate) mod host_floor;
