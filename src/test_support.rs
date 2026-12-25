//! Fixture builders shared by the crate's unit-test modules.

use crate::composition::{Composition, Element};

pub(crate) fn element(symbol: &str) -> Element {
    Element::new(symbol).unwrap()
}

pub(crate) fn composition(pairs: &[(&str, f64)]) -> Composition {
    Composition::new(pairs.iter().map(|&(sym, amt)| (element(sym), amt))).unwrap()
}
