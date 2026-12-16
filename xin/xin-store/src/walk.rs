//! Graph traversals over store objects, Nix paths and files (D-118): the one place that
//! walks "everything reachable from these". Iterative, with an explicit stack, so a deep
//! chain of references cannot overflow the call stack.
//!
//! A node is expanded (`next` is called) at most once, so cycles end: a node already seen
//! is simply not followed again.

use std::collections::BTreeSet;

/// Everything reachable from `roots` (roots included), following `next`. Fails with the
/// first error `next` returns. To skip nodes, filter them out of what `next` yields (or
/// return an empty list for them).
pub fn reach<N, E, I>(
    roots: impl IntoIterator<Item = N>,
    mut next: impl FnMut(&N) -> Result<I, E>,
) -> Result<BTreeSet<N>, E>
where
    N: Ord + Clone,
    I: IntoIterator<Item = N>,
{
    let mut seen = BTreeSet::new();
    let mut todo: Vec<N> = roots.into_iter().collect();
    while let Some(n) = todo.pop() {
        if seen.contains(&n) {
            continue;
        }
        todo.extend(next(&n)?);
        seen.insert(n);
    }
    Ok(seen)
}

/// The same nodes as [`reach`], each after everything it reaches (dependencies first, a
/// depth-first post-order): roots in the order given, each node's successors in the order
/// `next` yields them, each node once. On a cycle, the node that closes it is not
/// followed again, so it may come before a node it reaches.
pub fn post_order<N, E, I>(
    roots: impl IntoIterator<Item = N>,
    mut next: impl FnMut(&N) -> Result<I, E>,
) -> Result<Vec<N>, E>
where
    N: Ord + Clone,
    I: IntoIterator<Item = N>,
{
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    for root in roots {
        if !seen.insert(root.clone()) {
            continue;
        }
        let mut stack = vec![(root.clone(), next(&root)?.into_iter())];
        while let Some((node, succ)) = stack.last_mut() {
            match succ.next() {
                Some(s) => {
                    if seen.insert(s.clone()) {
                        let it = next(&s)?.into_iter();
                        stack.push((s, it));
                    }
                }
                None => {
                    order.push(node.clone());
                    stack.pop();
                }
            }
        }
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::convert::Infallible;

    fn graph(edges: &[(u32, &[u32])]) -> BTreeMap<u32, Vec<u32>> {
        edges.iter().map(|(k, v)| (*k, v.to_vec())).collect()
    }

    fn succ(g: &BTreeMap<u32, Vec<u32>>) -> impl FnMut(&u32) -> Result<Vec<u32>, Infallible> + '_ {
        |n| Ok(g.get(n).cloned().unwrap_or_default())
    }

    #[test]
    fn diamond() {
        let g = graph(&[(1, &[2, 3]), (2, &[4]), (3, &[4]), (4, &[])]);
        assert_eq!(reach([1], succ(&g)).unwrap(), BTreeSet::from([1, 2, 3, 4]));
        assert_eq!(post_order([1], succ(&g)).unwrap(), vec![4, 2, 3, 1]);
        // Roots in the given order; seen nodes are not repeated.
        assert_eq!(post_order([3, 1], succ(&g)).unwrap(), vec![4, 3, 2, 1]);
        assert_eq!(reach([], succ(&g)).unwrap(), BTreeSet::new());
    }

    #[test]
    fn cycle_ends() {
        let g = graph(&[(1, &[2]), (2, &[1, 3]), (3, &[3])]);
        assert_eq!(reach([1], succ(&g)).unwrap(), BTreeSet::from([1, 2, 3]));
        assert_eq!(post_order([1], succ(&g)).unwrap(), vec![3, 2, 1]);
    }

    #[test]
    fn deep_chain() {
        let n = 100_000u32;
        let next = |i: &u32| Ok::<_, Infallible>(if *i + 1 < n { vec![*i + 1] } else { vec![] });
        assert_eq!(reach([0], next).unwrap().len(), n as usize);
        let order = post_order([0], next).unwrap();
        assert_eq!(order.len(), n as usize);
        assert_eq!((order[0], order[n as usize - 1]), (n - 1, 0));
    }

    #[test]
    fn error_from_next() {
        let g = graph(&[(1, &[2]), (2, &[3]), (3, &[])]);
        let next = |n: &u32| {
            if *n == 3 {
                Err(format!("no {n}"))
            } else {
                Ok(g[n].clone())
            }
        };
        assert_eq!(reach([1], next).unwrap_err(), "no 3");
        assert_eq!(post_order([1], next).unwrap_err(), "no 3");
    }
}
