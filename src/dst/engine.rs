use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Resource {
    ClientToHost,
    HostToClient,
    EventsQueue,
    WriterQueue,
    BackendStdin,
    BackendStdout,
    EditorState,
    HostState,
    WatchdogState,
    Worker(usize),
    FaultBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Access {
    pub(super) res: Resource,
    pub(super) write: bool,
}

impl Access {
    pub(super) const fn read(res: Resource) -> Self {
        Self { res, write: false }
    }

    pub(super) const fn write(res: Resource) -> Self {
        Self { res, write: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum ActorId {
    EditorSend,
    EditorRecv,
    ClientPump,
    ServerPump,
    HostLoop,
    Writer,
    Watchdog,
    FileWorker(usize),
    WorkerCrash(usize),
    WatchdogCrash,
    WatchdogEarlyExit,
    ServerReqEmitter,
}

#[derive(Debug, Clone)]
pub(super) struct StepMeta {
    pub(super) actor: ActorId,
    pub(super) accesses: Vec<Access>,
    pub(super) global: bool,
    pub(super) desc: String,
}

pub(super) fn conflicts(a: &StepMeta, b: &StepMeta) -> bool {
    if a.actor == b.actor || a.global || b.global {
        return true;
    }
    for x in &a.accesses {
        for y in &b.accesses {
            if x.res == y.res && (x.write || y.write) {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Bounded & Unbounded Sleep Sets Pruning & Full Explorer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchMode {
    Full,
    SleepSets,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct TerminalSummary {
    pub(super) host_exit_code: Option<i32>,
    pub(super) host_disconnected: bool,
    pub(super) pending_count: usize,
    pub(super) response_summary: Vec<(String, Vec<Option<i64>>)>,
    pub(super) show_message_count: usize,
    pub(super) spurious_restarts: usize,
}

impl TerminalSummary {
    pub(super) fn from_state(s: &SimState) -> Self {
        let response_summary = s
            .editor_responses
            .iter()
            .map(|(k, vals)| {
                let codes = vals
                    .iter()
                    .map(|v| v.pointer("/error/code").and_then(Value::as_i64))
                    .collect();
                (k.clone(), codes)
            })
            .collect();
        let show_message_count = s
            .editor_notifications
            .iter()
            .filter(|n| n["method"] == "window/showMessage")
            .count();
        Self {
            host_exit_code: s.host_exit_code,
            host_disconnected: s.host_disconnected_error,
            pending_count: s.session.pending_ids().len(),
            response_summary,
            show_message_count,
            spurious_restarts: s.watchdog.spurious_synthetic_restarts,
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(super) struct Violation {
    pub(super) reason: String,
    pub(super) schedule: Vec<usize>,
    pub(super) trace: Vec<String>,
}

#[derive(Debug)]
pub(super) struct ExploreReport {
    pub(super) runs: usize,
    pub(super) quiescent_runs: usize,
    pub(super) sleep_pruned: usize,
    pub(super) max_depth: usize,
    pub(super) complete: bool,
    pub(super) elapsed_ms: f64,
    pub(super) sometimes_hits: BTreeMap<&'static str, usize>,
    pub(super) outcomes: BTreeSet<TerminalSummary>,
    pub(super) violation: Option<Violation>,
}

pub(super) type Invariant = Box<dyn Fn(&SimState) -> Result<(), String>>;

pub(super) struct Spec {
    pub(super) cfg: SimConfig,
    pub(super) always: Invariant,
    pub(super) at_quiescence: Invariant,
    pub(super) required_sometimes: Vec<&'static str>,
    pub(super) max_preemptions: Option<usize>,
    pub(super) max_runs: usize,
    pub(super) stop_on_first_violation: bool,
}

pub(super) fn explore(spec: &Spec, mode: SearchMode) -> ExploreReport {
    let started = Instant::now();
    let mut report = ExploreReport {
        runs: 0,
        quiescent_runs: 0,
        sleep_pruned: 0,
        max_depth: 0,
        complete: true,
        elapsed_ms: 0.0,
        sometimes_hits: BTreeMap::new(),
        outcomes: BTreeSet::new(),
        violation: None,
    };
    let init = SimState::new(spec.cfg.clone());
    let mut schedule = Vec::new();
    let mut trace = Vec::new();
    dfs(
        spec,
        mode,
        init,
        None,
        0,
        Vec::new(),
        &mut schedule,
        &mut trace,
        &mut report,
    );
    report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dfs(
    spec: &Spec,
    mode: SearchMode,
    state: SimState,
    cur: Option<ActorId>,
    preemptions: usize,
    mut sleep: Vec<StepMeta>,
    schedule: &mut Vec<usize>,
    trace: &mut Vec<String>,
    report: &mut ExploreReport,
) {
    if !report.complete || (spec.stop_on_first_violation && report.violation.is_some()) {
        return;
    }
    if schedule.len() > report.max_depth {
        report.max_depth = schedule.len();
    }

    if let Err(reason) = (spec.always)(&state) {
        report.runs += 1;
        if report.violation.is_none() {
            report.violation = Some(Violation {
                reason,
                schedule: schedule.clone(),
                trace: trace.clone(),
            });
        }
        return;
    }

    let mut enabled = state.enabled_actors();
    if enabled.is_empty() {
        report.runs += 1;
        report.quiescent_runs += 1;
        for &tag in &state.sometimes {
            *report.sometimes_hits.entry(tag).or_insert(0) += 1;
        }
        report.outcomes.insert(TerminalSummary::from_state(&state));
        if let Err(reason) = (spec.at_quiescence)(&state)
            && report.violation.is_none()
        {
            report.violation = Some(Violation {
                reason,
                schedule: schedule.clone(),
                trace: trace.clone(),
            });
        }
        if report.runs >= spec.max_runs {
            report.complete = false;
        }
        return;
    }

    // Rule 1 (cur first): put continuing actor `cur` first if enabled.
    let cur_enabled = cur.is_some_and(|c| enabled.contains(&c));
    if cur_enabled {
        let c = cur.unwrap();
        if let Some(pos) = enabled.iter().position(|&a| a == c) {
            enabled.swap(0, pos);
        }
    }

    let mut any_explored = false;
    let last_choice = enabled.len() - 1;
    let mut state = Some(state);
    for (choice_idx, &actor) in enabled.iter().enumerate() {
        if !report.complete || (spec.stop_on_first_violation && report.violation.is_some()) {
            return;
        }
        let is_free = !cur_enabled;
        let is_preempt = cur_enabled && cur != Some(actor);
        if is_preempt && spec.max_preemptions.is_some_and(|max| preemptions >= max) {
            continue;
        }
        if mode == SearchMode::SleepSets && sleep.iter().any(|s| s.actor == actor) {
            report.sleep_pruned += 1;
            continue;
        }

        any_explored = true;
        let mut next_state = if choice_idx == last_choice {
            state.take()
        } else {
            state.clone()
        }
        .expect("only the last choice consumes the state");
        let meta = next_state.step(actor);

        let next_sleep = if mode == SearchMode::SleepSets {
            sleep
                .iter()
                .filter(|s| !conflicts(s, &meta))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        schedule.push(choice_idx);
        trace.push(meta.desc.clone());
        dfs(
            spec,
            mode,
            next_state,
            Some(actor),
            preemptions + usize::from(is_preempt),
            next_sleep,
            schedule,
            trace,
            report,
        );
        trace.pop();
        schedule.pop();

        // Sleep Sets rules under preemption bounding:
        // - never sleep `free` steps under preemption bounding
        // - never sleep `preempt` steps under preemption bounding
        if mode == SearchMode::SleepSets {
            let allow_sleep = match spec.max_preemptions {
                Some(_) => !is_free && !is_preempt,
                None => true,
            };
            if allow_sleep {
                sleep.push(meta);
            }
        }
    }

    if !any_explored {
        report.runs += 1;
        if report.runs >= spec.max_runs {
            report.complete = false;
        }
    }
}

pub(super) fn replay_schedule(
    spec: &Spec,
    schedule: &[usize],
) -> Result<Vec<String>, (String, Vec<String>)> {
    let mut state = SimState::new(spec.cfg.clone());
    let mut cur: Option<ActorId> = None;
    let mut trace = Vec::new();
    for &choice in schedule {
        if let Err(reason) = (spec.always)(&state) {
            return Err((reason, trace));
        }
        let mut enabled = state.enabled_actors();
        if enabled.is_empty() {
            break;
        }
        if let Some(c) = cur
            && let Some(pos) = enabled.iter().position(|&a| a == c)
        {
            enabled.swap(0, pos);
        }
        let actor = enabled.get(choice).copied().unwrap_or_else(|| enabled[0]);
        let meta = state.step(actor);
        trace.push(meta.desc);
        cur = Some(actor);
    }
    while !state.enabled_actors().is_empty() {
        if let Err(reason) = (spec.always)(&state) {
            return Err((reason, trace));
        }
        let mut enabled = state.enabled_actors();
        if let Some(c) = cur
            && let Some(pos) = enabled.iter().position(|&a| a == c)
        {
            enabled.swap(0, pos);
        }
        let actor = enabled[0];
        let meta = state.step(actor);
        trace.push(meta.desc);
        cur = Some(actor);
    }
    if let Err(reason) = (spec.at_quiescence)(&state) {
        return Err((reason, trace));
    }
    Ok(trace)
}

pub(super) fn assert_full_matches_sleep_sets(
    name: &str,
    spec: &Spec,
) -> (ExploreReport, ExploreReport) {
    let full = explore(spec, SearchMode::Full);
    let dpor = explore(spec, SearchMode::SleepSets);
    let reduction = if full.runs > 0 {
        (1.0 - (dpor.runs as f64 / full.runs as f64)) * 100.0
    } else {
        0.0
    };
    eprintln!(
        "[{name}] Full: runs={} (q={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        full.runs,
        full.quiescent_runs,
        full.max_depth,
        full.complete,
        full.violation.is_some(),
        full.elapsed_ms,
        full.sometimes_hits
    );
    eprintln!(
        "[{name}] SleepSets: runs={} (q={}, pruned={}) reduction={:.1}% depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        dpor.runs,
        dpor.quiescent_runs,
        dpor.sleep_pruned,
        reduction,
        dpor.max_depth,
        dpor.complete,
        dpor.violation.is_some(),
        dpor.elapsed_ms,
        dpor.sometimes_hits
    );
    assert!(full.complete, "[{name}] Full hit max_runs (incomplete!)");
    assert!(dpor.complete, "[{name}] DPOR hit max_runs (incomplete!)");
    assert_eq!(
        full.violation.is_some(),
        dpor.violation.is_some(),
        "[{name}] Full vs SleepSets violation mismatch!"
    );
    if full.violation.is_none() {
        assert_eq!(
            full.outcomes, dpor.outcomes,
            "[{name}] Full vs SleepSets terminal outcome set mismatch!"
        );
        for req in &spec.required_sometimes {
            assert!(
                full.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
                "[{name}] Full missed required Sometimes: {req}"
            );
            assert!(
                dpor.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
                "[{name}] DPOR missed required Sometimes: {req}"
            );
        }
    }
    (full, dpor)
}

pub(super) fn assert_sleep_sets_complete(name: &str, spec: &Spec) -> ExploreReport {
    let dpor = explore(spec, SearchMode::SleepSets);
    eprintln!(
        "[{name}] DPOR-only: runs={} (q={}, pruned={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        dpor.runs,
        dpor.quiescent_runs,
        dpor.sleep_pruned,
        dpor.max_depth,
        dpor.complete,
        dpor.violation.is_some(),
        dpor.elapsed_ms,
        dpor.sometimes_hits
    );
    assert!(dpor.complete, "[{name}] DPOR hit max_runs (incomplete!)");
    assert!(
        dpor.violation.is_none(),
        "[{name}] SleepSets violation: {:?}",
        dpor.violation
    );
    for req in &spec.required_sometimes {
        assert!(
            dpor.sometimes_hits.get(req).copied().unwrap_or(0) > 0,
            "[{name}] DPOR missed required Sometimes: {req}"
        );
    }
    dpor
}

// ---------------------------------------------------------------------------
// Scenarios S1 - S8
// ---------------------------------------------------------------------------
