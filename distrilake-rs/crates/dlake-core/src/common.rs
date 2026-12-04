//! Algorithmic helper shared by the protocols (the transport lives in `comm`).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};

use crate::dag::Dag;

/// b(m) is now present locally: return the modules whose imports are now all present.
///
/// `missing` must hold a counter for every module of `dag` (the callers build it from
/// `dag.deps`). A module missing from it is a broken invariant, reported as an error instead of
/// a panic or a subtraction under zero.
pub fn arrived(
    m: &str,
    dag: &Dag,
    have: &mut BTreeSet<String>,
    missing: &mut BTreeMap<&str, usize>,
) -> Result<Vec<String>> {
    let mut ready = Vec::new();
    if !have.insert(m.to_string()) {
        return Ok(ready);
    }
    let Some(kids) = dag.kids.get(m) else {
        return Ok(ready); // callers check membership; never index with an unknown name
    };
    for k in kids {
        let n = missing
            .get_mut(k.as_str())
            .with_context(|| format!("module {k} has no missing-import counter (arrived({m}))"))?;
        *n -= 1;
        if *n == 0 {
            ready.push(k.clone());
        }
    }
    Ok(ready)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dag() -> Dag {
        Dag::new(
            [
                ("A".to_string(), vec![]),
                ("B".to_string(), vec!["A".to_string()]),
                ("C".to_string(), vec!["A".to_string()]),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap()
    }

    #[test]
    fn arriving_unlocks_the_modules_that_were_waiting() {
        let dag = dag();
        let mut have = BTreeSet::new();
        let mut missing: BTreeMap<&str, usize> = dag
            .deps
            .iter()
            .map(|(m, d)| (m.as_str(), d.len()))
            .collect();
        assert_eq!(
            arrived("A", &dag, &mut have, &mut missing).unwrap(),
            ["B", "C"]
        );
        // a duplicate arrival is harmless and unlocks nothing
        assert!(arrived("A", &dag, &mut have, &mut missing)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_module_without_a_counter_is_an_error() {
        let dag = dag();
        let mut have = BTreeSet::new();
        let mut missing: BTreeMap<&str, usize> = BTreeMap::new();
        let err = arrived("A", &dag, &mut have, &mut missing).unwrap_err();
        assert!(err.to_string().contains("no missing-import counter"));
    }
}
