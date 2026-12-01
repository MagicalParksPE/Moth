//! `moth-host` — the map from stable names to the numbers a given Phoenix
//! build assigns host calls, events, fields and modules.
//!
//! Those numbers are renumbered freely between builds, so Moth never hardcodes
//! them: it discovers them at startup (on iOS, from the host's Swift name
//! table) and looks everything up by name. Gateway events are referenced by
//! their string dispatch name (e.g. `MESSAGE_CREATE`); a name the running build
//! lacks resolves to [`Lookup::NotInThisBuild`]. The on-device discovery is M3;
//! the name→number table abstraction is defined now.

use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Method,
    Event,
    Field,
    Module,
}

#[derive(Debug, PartialEq)]
pub enum Lookup {
    Found(u32),
    NotInThisBuild,
}

/// Name→number table, populated at startup by the platform layer.
#[derive(Default)]
pub struct HostTable {
    map: HashMap<(Kind, String), u32>,
}

impl HostTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, kind: Kind, name: impl Into<String>, number: u32) {
        self.map.insert((kind, name.into()), number);
    }

    #[must_use]
    pub fn resolve(&self, kind: Kind, name: &str) -> Lookup {
        self.map
            .get(&(kind, name.to_owned()))
            .map_or(Lookup::NotInThisBuild, |n| Lookup::Found(*n))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_by_name() {
        let mut t = HostTable::new();
        t.insert(Kind::Event, "MESSAGE_CREATE", 42);
        assert_eq!(t.resolve(Kind::Event, "MESSAGE_CREATE"), Lookup::Found(42));
        assert_eq!(t.resolve(Kind::Event, "NOPE"), Lookup::NotInThisBuild);
    }
}
