//! [`FromWire`] turns an owned wire value back into the in-process value it was
//! projected from, for a front end that draws a session it reads over a link.
//!
//! It is the inverse of [`Project`]: `wire_struct!`, `wire_unit_enum!` and
//! `carried!` generate both directions, and each hand-written projection has its
//! reverse right below it. Handles that only mean something inside the host
//! come back empty. A [`WireLarge`] reference is read before the reverse, never
//! inside it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::frame::NativeError;
use super::payload::WireLarge;
use super::project::Project;

pub trait FromWire: Project + Sized {
    fn from_wire(wire: Self::Wire) -> Result<Self, NativeError>;
}

impl<T: FromWire> FromWire for Vec<T> {
    fn from_wire(wire: Vec<T::Wire>) -> Result<Self, NativeError> {
        wire.into_iter().map(T::from_wire).collect()
    }
}

impl<T: FromWire> FromWire for Option<T> {
    fn from_wire(wire: Option<T::Wire>) -> Result<Self, NativeError> {
        wire.map(T::from_wire).transpose()
    }
}

impl<T: FromWire> FromWire for Box<T> {
    fn from_wire(wire: Box<T::Wire>) -> Result<Self, NativeError> {
        T::from_wire(*wire).map(Box::new)
    }
}

impl<T: FromWire> FromWire for Arc<T> {
    fn from_wire(wire: T::Wire) -> Result<Self, NativeError> {
        T::from_wire(wire).map(Arc::new)
    }
}

impl FromWire for Arc<str> {
    fn from_wire(wire: String) -> Result<Self, NativeError> {
        Ok(wire.into())
    }
}

/// A static string the host named from its own constants, such as a decision's cause. Each
/// distinct value is leaked once and shared by every later copy, so the set stays as small as
/// the host's.
impl FromWire for &'static str {
    fn from_wire(wire: String) -> Result<Self, NativeError> {
        static INTERNED: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
        let mut interned = INTERNED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = interned.get(wire.as_str()) {
            return Ok(known);
        }
        let leaked: &'static str = wire.leak();
        interned.insert(leaked);
        Ok(leaked)
    }
}

impl<V: FromWire> FromWire for BTreeMap<String, V> {
    fn from_wire(wire: BTreeMap<String, V::Wire>) -> Result<Self, NativeError> {
        wire.into_iter()
            .map(|(key, value)| Ok((key, V::from_wire(value)?)))
            .collect()
    }
}

/// The value a [`WireLarge`] carried inline. A reference the front end has not read yet
/// fails: it is read with [`WireLarge::resolve`] before the event is reversed.
pub fn inline<T>(large: WireLarge<T>) -> Result<T, NativeError> {
    match large {
        WireLarge::Inline(value) => Ok(value),
        WireLarge::Reference(reference) => Err(NativeError::Unread { id: reference.id }),
    }
}

