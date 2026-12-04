//! Algorithmic helper shared by the protocols (the transport lives in `comm`).

use std::collections::{BTreeMap, BTreeSet};

use crate::dag::Dag;

/// b(m) is now present locally: return the modules whose imports are now all present.
pub fn arrived(
    m: &str,
    dag: &Dag,
    have: &mut BTreeSet<String>,
    missing: &mut BTreeMap<&str, usize>,
) -> Vec<String> {
    let mut ready = Vec::new();
    if !have.insert(m.to_string()) {
        return ready;
    }
    let Some(kids) = dag.kids.get(m) else {
        return ready; // callers check membership; never index with an unknown name
    };
    for k in kids {
        let n = missing.get_mut(k.as_str()).unwrap();
        *n -= 1;
        if *n == 0 {
            ready.push(k.clone());
        }
    }
    ready
}
