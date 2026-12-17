//! Algorithmic helper shared by the protocols (the transport lives in `comm`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, Result};

use crate::dag::Dag;

/// b(m) is now present locally: return the modules that are now ready to build.
///
/// A bundle can arrive before the bundles of the module's imports (different senders and
/// connections have no common ordering). Such a module is present but not in `have` yet: `have`
/// holds only modules whose **entire transitive import closure** is present, because Lake (and a
/// direct `lean` invocation) rebuilds any dependency whose artifacts or `.trace` are not local.
/// The module is held as soon as its imports are held, which in turn can hold importers that
/// already arrived and unlock the ones that have not.
///
/// `missing` must hold a counter for every module of `dag` (the callers build it from `dag.deps`).
/// A module missing from it is a broken invariant, reported as an error instead of a panic or a
/// subtraction under zero.
pub fn arrived(
    m: &str,
    dag: &Dag,
    present: &mut BTreeSet<String>,
    have: &mut BTreeSet<String>,
    missing: &mut BTreeMap<&str, usize>,
) -> Result<Vec<String>> {
    let m_missing = *missing
        .get(m)
        .with_context(|| format!("module {m} has no missing-import counter (arrived({m}))"))?;
    if !present.insert(m.to_string()) {
        return Ok(Vec::new());
    }
    let mut ready = Vec::new();
    let mut closing = VecDeque::new();
    if m_missing == 0 {
        closing.push_back(m.to_string());
    }
    while let Some(x) = closing.pop_front() {
        if !have.insert(x.clone()) {
            continue;
        }
        let Some(kids) = dag.kids.get(&x) else {
            continue; // callers check membership; never index with an unknown name
        };
        for k in kids {
            let n = missing.get_mut(k.as_str()).with_context(|| {
                format!("module {k} has no missing-import counter (arrived({x}))")
            })?;
            *n -= 1;
            if *n == 0 {
                if present.contains(k) {
                    // its bundle already arrived; it only waited for this import
                    closing.push_back(k.clone());
                } else {
                    ready.push(k.clone());
                }
            }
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
        let mut present = BTreeSet::new();
        let mut have = BTreeSet::new();
        let mut missing: BTreeMap<&str, usize> = dag
            .deps
            .iter()
            .map(|(m, d)| (m.as_str(), d.len()))
            .collect();
        assert_eq!(
            arrived("A", &dag, &mut present, &mut have, &mut missing).unwrap(),
            ["B", "C"]
        );
        // a duplicate arrival is harmless and unlocks nothing
        assert!(arrived("A", &dag, &mut present, &mut have, &mut missing)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_bundle_that_arrives_before_its_imports_waits_for_them() {
        let dag = Dag::new(
            [
                ("A".to_string(), vec![]),
                ("B".to_string(), vec!["A".to_string()]),
                ("C".to_string(), vec!["B".to_string()]),
                ("D".to_string(), vec!["C".to_string()]),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let mut present = BTreeSet::new();
        let mut have = BTreeSet::new();
        let mut missing: BTreeMap<&str, usize> = dag
            .deps
            .iter()
            .map(|(m, d)| (m.as_str(), d.len()))
            .collect();

        // C and B arrive first, out of order: neither is usable yet, and nothing is ready.
        assert!(arrived("C", &dag, &mut present, &mut have, &mut missing)
            .unwrap()
            .is_empty());
        assert!(arrived("B", &dag, &mut present, &mut have, &mut missing)
            .unwrap()
            .is_empty());
        assert!(!have.contains("B") && !have.contains("C"));
        assert!(present.contains("B") && present.contains("C"));

        // A completes the closure: A, then the already-present B and C become usable together,
        // and D (which has not arrived) becomes ready to build.
        assert_eq!(
            arrived("A", &dag, &mut present, &mut have, &mut missing).unwrap(),
            ["D"]
        );
        let held: BTreeSet<String> = ["A", "B", "C"].into_iter().map(String::from).collect();
        assert_eq!(have, held);
        assert!(!present.contains("D"));
    }

    #[test]
    fn a_module_without_a_counter_is_an_error() {
        let dag = dag();
        let mut present = BTreeSet::new();
        let mut have = BTreeSet::new();
        let mut missing: BTreeMap<&str, usize> = BTreeMap::new();
        let err = arrived("A", &dag, &mut present, &mut have, &mut missing).unwrap_err();
        assert!(err.to_string().contains("no missing-import counter"));
    }
}
