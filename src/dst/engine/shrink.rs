use super::*;

// A schedule is a prefix. Continue the current actor when possible, otherwise
// take the first enabled actor. Check invariants in the same order as dfs.
pub(super) fn replay(
    spec: &Spec,
    cfg: SimConfig,
    schedule: &[usize],
) -> Result<Vec<String>, Violation> {
    let mut state = SimState::new(cfg);
    let mut cur = None;
    let mut trace = Vec::new();
    let mut preemptions = 0;
    loop {
        let mut enabled = state.enabled_actors();
        let failure = match (spec.always)(&state) {
            Err(reason) => Some((reason, false)),
            Ok(()) if enabled.is_empty() => (spec.at_quiescence)(&state)
                .err()
                .map(|reason| (reason, true)),
            Ok(()) => None,
        };
        if let Some((reason, at_quiescence)) = failure {
            return Err(Violation {
                reason,
                at_quiescence,
                trace,
                schedule: schedule.to_vec(),
                kept_edits: Vec::new(),
            });
        }
        if enabled.is_empty() {
            return Ok(trace);
        }
        let choice = schedule.get(trace.len()).copied().unwrap_or(0);
        if let Some(pos) = enabled.iter().position(|&a| Some(a) == cur) {
            enabled.swap(0, pos);
            preemptions += usize::from(choice != 0);
        }
        if choice >= enabled.len() || spec.max_preemptions.is_some_and(|max| preemptions > max) {
            // Invalid candidates cannot witness an invariant failure.
            return Ok(trace);
        }
        let actor = enabled[choice];
        trace.push(state.step(actor).desc);
        cur = Some(actor);
    }
}

// Visit each distinct order-preserving subsequence of a given length once.
// Choosing the first occurrence leaves the largest possible suffix.
fn find<T>(
    items: &[usize],
    count: usize,
    prefix: &mut Vec<usize>,
    test: &mut impl FnMut(&[usize]) -> Option<T>,
) -> Option<T> {
    if count == 0 {
        return test(prefix);
    }
    for i in 0..=items.len().checked_sub(count)? {
        if items[..i].contains(&items[i]) {
            continue;
        }
        prefix.push(items[i]);
        let result = find(&items[i + 1..], count - 1, prefix, test);
        prefix.pop();
        if result.is_some() {
            return result;
        }
    }
    None
}

pub(super) fn minimize(spec: &Spec, failure: &mut Violation) {
    let edits: Vec<_> = spec
        .cfg
        .script
        .iter()
        .enumerate()
        .filter_map(|(i, action)| {
            matches!(action, ClientAction::Send(msg) if msg["method"] == "textDocument/didChange")
                .then_some(i)
        })
        .collect();
    if edits.is_empty() {
        return;
    }
    // An explicit suffix of zeroes is identical to the replay default.
    let end = failure
        .schedule
        .iter()
        .rposition(|&choice| choice != 0)
        .map_or(0, |i| i + 1);
    let choices = &failure.schedule[..end];
    // Search by total retained length, preferring fewer edits on ties.
    // A greedy deletion pass alone can miss a smaller non-monotone witness.
    for size in 0..=edits.len() + choices.len() {
        for n in size.saturating_sub(choices.len())..=size.min(edits.len()) {
            let witness = find(&edits, n, &mut Vec::new(), &mut |keep| {
                let mut cfg = spec.cfg.clone();
                for &index in edits.iter().rev() {
                    if !keep.contains(&index) {
                        cfg.script.remove(index);
                    }
                }
                find(choices, size - n, &mut Vec::new(), &mut |schedule| {
                    if schedule.last() == Some(&0) {
                        return None;
                    }
                    let mut candidate = replay(spec, cfg.clone(), schedule).err()?;
                    if candidate.reason != failure.reason
                        || candidate.at_quiescence != failure.at_quiescence
                    {
                        return None;
                    }
                    candidate.kept_edits = keep.to_vec();
                    Some(candidate)
                })
            });
            if let Some(witness) = witness {
                *failure = witness;
                return;
            }
        }
    }
    unreachable!("the original DFS trace must replay")
}
