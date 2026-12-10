//! Resolves exact and wildcard choreography edges for a closed state domain.

/// Resolves a transition table in row-major order, including an empty diagonal.
/// `None` on either side of an edge denotes a wildcard. Exact edges win over
/// either wildcard. Two wildcard edges of equal rank require an exact edge.
pub fn resolve_choreography<'a>(
    cases: usize,
    edges: impl IntoIterator<Item = (Option<&'a [u32]>, Option<&'a [u32]>)>,
) -> Option<Vec<Option<usize>>> {
    let slots = cases.checked_mul(cases).filter(|&count| count <= 16_384)?;
    let mut exact = vec![None; slots];
    let mut exits = vec![None; cases];
    let mut entries = vec![None; cases];
    for (edge, (from, to)) in edges.into_iter().enumerate() {
        let valid = |states: &[u32]| {
            !states.is_empty() && states.array_windows().all(|[left, right]| left < right)
        };
        if from.is_some_and(|states| !valid(states)) || to.is_some_and(|states| !valid(states)) {
            return None;
        }
        match (from, to) {
            (None, None) => return None,
            (Some(states), None) | (None, Some(states)) if cases > 1 => {
                let wildcards = if from.is_some() {
                    &mut exits
                } else {
                    &mut entries
                };
                for &index in states {
                    if wildcards.get_mut(index as usize)?.replace(edge).is_some() {
                        return None;
                    }
                }
            }
            (Some(from), Some(to)) => {
                let mut covered = false;
                for &from in from {
                    for &to in to {
                        let (from, to) = (from as usize, to as usize);
                        if from >= cases || to >= cases {
                            return None;
                        }
                        if from != to {
                            if exact.get_mut(from * cases + to)?.replace(edge).is_some() {
                                return None;
                            }
                            covered = true;
                        }
                    }
                }
                if !covered {
                    return None;
                }
            }
            _ => return None,
        }
    }
    for (from, (exit, row)) in exits
        .into_iter()
        .zip(exact.chunks_mut(cases.max(1)))
        .enumerate()
    {
        for (to, (slot, &entry)) in row.iter_mut().zip(&entries).enumerate() {
            if from != to && slot.is_none() {
                if exit.is_some() && entry.is_some() {
                    return None;
                }
                *slot = exit.or(entry);
            }
        }
    }
    Some(exact)
}
