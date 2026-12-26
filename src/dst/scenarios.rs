use super::*;

// ---------------------------------------------------------------------------
// Standard Invariants & Scenario Builders
// ---------------------------------------------------------------------------

fn standard_always(s: &SimState) -> Result<(), String> {
    if let Some(err) = &s.host_forwarded_stale_result {
        return Err(err.clone());
    }
    if let Some(err) = &s.host_forwarded_cancelled_result {
        return Err(err.clone());
    }
    if let Some(err) = &s.host_forwarded_unsupported_server_req {
        return Err(err.clone());
    }
    for (id, resps) in &s.editor_responses {
        if resps.len() > 1 {
            return Err(format!("duplicate responses for id={id}: {resps:?}"));
        }
    }
    Ok(())
}

/// Verifies that all expected requests completed with zero stuck pending requests,
/// and that driving clean shutdown+exit from this quiescent state succeeds with exit code 0.
fn active_phase_quiescence(expected_req_ids: Vec<Value>) -> Invariant {
    Box::new(move |s: &SimState| {
        if !s.session.pending_ids().is_empty() {
            return Err(format!(
                "quiescence reached with stuck pending requests: {:?}",
                s.session.pending_ids()
            ));
        }
        for id in &expected_req_ids {
            let key = SimState::id_key(id);
            if !s.editor_responses.contains_key(&key) {
                return Err(format!("request id={id} never received a response"));
            }
        }
        // Verify clean teardown from this quiescent state!
        let mut teardown = s.clone();
        teardown.in_setup = true; // disable further faults during teardown check
        teardown.script = vec![
            ClientAction::Send(msg_shutdown(99)),
            ClientAction::WaitResponse(json!(99)),
            ClientAction::Send(msg_exit()),
            ClientAction::CloseStdin,
        ]
        .into();
        teardown.script_pc = 0;
        teardown.run_to_quiescence_deterministic();
        if teardown.host_alive || teardown.host_exit_code != Some(0) {
            return Err(format!(
                "clean teardown failed from quiescent state: alive={} exit={:?}",
                teardown.host_alive, teardown.host_exit_code
            ));
        }
        Ok(())
    })
}

fn msg_init(id: i64, refresh: bool, registration: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "capabilities": {
                "workspace": {
                    "semanticTokens": {"refreshSupport": refresh},
                    "didChangeWatchedFiles": {"dynamicRegistration": registration}
                }
            }
        }
    })
}

fn msg_initialized() -> Value {
    json!({"jsonrpc": "2.0", "method": "initialized", "params": {}})
}

fn msg_did_open(uri: &str, version: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {"textDocument": {"uri": uri, "languageId": "lean4", "version": version, "text": "def a := 1"}}
    })
}

fn msg_did_change(uri: &str, version: i64, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri, "version": version},
            "contentChanges": [{"text": text}]
        }
    })
}

fn msg_did_close(uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didClose",
        "params": {"textDocument": {"uri": uri}}
    })
}

fn msg_hover(id: Value, uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "textDocument/hover",
        "params": {"textDocument": {"uri": uri}, "position": {"line": 0, "character": 4}}
    })
}

fn msg_cancel(id: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "$/cancelRequest",
        "params": {"id": id}
    })
}

fn msg_shutdown(id: i64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "shutdown", "params": null})
}

fn msg_exit() -> Value {
    json!({"jsonrpc": "2.0", "method": "exit"})
}

fn setup_open_a(refresh: bool, reg: bool) -> Vec<ClientAction> {
    vec![
        ClientAction::Send(msg_init(1, refresh, reg)),
        ClientAction::WaitResponse(json!(1)),
        ClientAction::Send(msg_initialized()),
        ClientAction::Send(msg_did_open(URI_A, 1)),
    ]
}

fn spec_s1_edit_race(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec!["stale_response_suppressed", "fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s2_cancel_and_crash(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_cancel(json!(2))),
            ],
            max_worker_crashes: 1,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec![
            "cancel_rewrote_response_to_32800",
            "response_beat_cancel",
            "cancel_plus_worker_crash",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s3_fatal_inflight_race(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![ClientAction::Send(msg_hover(json!(2), URI_A))],
            max_worker_crashes: 1,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec![
            "hover_hit_before_crash_32902",
            "hover_after_fatal_restarted",
            "hover_crossed_fatal_in_flight",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s4_fatal_followup_and_double_crash(max_preemptions: Option<usize>) -> Spec {
    // Setup runs crash #1 deterministically? Actually we trigger crash #1 via a
    // single hover after fatal, and explore crash #2 concurrently with hover(2) & hover(3).
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
                ClientAction::Send(msg_hover(json!(3), URI_A)),
            ],
            max_worker_crashes: 2,
            worker_crash_uris: vec![0],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec![
            "hover_after_fatal_restarted",
            "hover_crossed_fatal_in_flight",
            "recovery_then_second_request",
            "double_crash_recovered",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6a_unsupported_server_reqs(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
            ],
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: vec![
                json!({"jsonrpc": "2.0", "id": 0, "method": "client/registerCapability", "params": {
                    "registrations": [{"id": "w", "method": "workspace/didChangeWatchedFiles"}]
                }}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "workspace/semanticTokens/refresh"}),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            active_phase_quiescence(vec![json!(1), json!(2)])(s)?;
            let reg = s
                .watchdog
                .server_req_responses
                .get("0")
                .ok_or_else(|| "missing response to registerCapability".to_string())?;
            if reg.pointer("/error/code").and_then(Value::as_i64) != Some(-32601) {
                return Err(format!("expected -32601 for registerCapability, got {reg}"));
            }
            let refr = s
                .watchdog
                .server_req_responses
                .get("2")
                .ok_or_else(|| "missing response to refresh".to_string())?;
            if refr.get("error").is_some() || refr["result"] != Value::Null {
                return Err(format!("expected null ack for refresh, got {refr}"));
            }
            Ok(())
        }),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6a_single_unsupported_reg(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
            ],
            client_supports_refresh: false,
            client_supports_registration: false,
            server_reqs: vec![json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "client/registerCapability",
                "params": {"registrations": [{"id": "w", "method": "workspace/didChangeWatchedFiles"}]}
            })],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            active_phase_quiescence(vec![json!(1), json!(2)])(s)?;
            let reg = s
                .watchdog
                .server_req_responses
                .get("2")
                .ok_or_else(|| "missing response to registerCapability".to_string())?;
            if reg.pointer("/error/code").and_then(Value::as_i64) != Some(-32601) {
                return Err(format!("expected -32601 for registerCapability, got {reg}"));
            }
            Ok(())
        }),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s6b_supported_server_reqs(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(true, true),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitAllResponses(vec![json!(2)]),
                ClientAction::WaitServerRequest("workspace/semanticTokens/refresh"),
            ],
            client_supports_refresh: true,
            client_supports_registration: true,
            server_reqs: vec![json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "workspace/semanticTokens/refresh"
            })],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2)]),
        required_sometimes: vec!["colliding_id_handled"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s7a_watchdog_crash_pending(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: setup_open_a(false, false),
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            max_watchdog_crashes: 1,
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            if !s.watchdog.alive {
                if s.host_alive {
                    return Err("host did not terminate after watchdog crash".to_string());
                }
                if s.host_exit_code != Some(255) {
                    return Err(format!(
                        "expected exit code 255 on watchdog crash, got {:?}",
                        s.host_exit_code
                    ));
                }
                let has_notice = s
                    .editor_notifications
                    .iter()
                    .any(|n| n["method"] == "window/showMessage" && n["params"]["type"] == 1);
                if !has_notice {
                    return Err(
                        "missing window/showMessage error notification on watchdog crash"
                            .to_string(),
                    );
                }
                if !s.session.pending_ids().is_empty() {
                    return Err(format!(
                        "host left unfailed pending requests on watchdog crash: {:?}",
                        s.session.pending_ids()
                    ));
                }
            } else if !s.session.pending_ids().is_empty() {
                return Err(format!("stuck pending: {:?}", s.session.pending_ids()));
            }
            Ok(())
        }),
        required_sometimes: vec![
            "crash_detected_via_server_closed",
            "crash_detected_via_write_failed",
        ],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s7b_exit_vs_watchdog_early_exit(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::WaitServerRequest("$/lean/extension"),
                ClientAction::Send(msg_shutdown(2)),
                ClientAction::WaitResponse(json!(2)),
            ],
            // Client sends a late response to a forwarded server request right before exit
            // while Watchdog exits cleanly after shutdown, so Writer can observe BrokenPipe
            // before HostLoop processes Client(exit).
            script: vec![
                ClientAction::Send(json!({"jsonrpc": "2.0", "id": 0, "result": null})),
                ClientAction::Send(msg_exit()),
                ClientAction::CloseStdin,
            ],
            server_reqs: vec![json!({"jsonrpc": "2.0", "id": 0, "method": "$/lean/extension"})],
            allow_watchdog_early_exit: true,
            manual_server_req_reply: true,
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            if s.host_alive {
                return Err("host did not terminate".to_string());
            }
            if s.session.exited() && s.watchdog.exit_code == Some(0) {
                if s.host_exit_code != Some(0) {
                    return Err(format!(
                        "exit raced with clean backend stop: got exit {:?} instead of 0",
                        s.host_exit_code
                    ));
                }
                if s.editor_notifications
                    .iter()
                    .any(|n| n["method"] == "window/showMessage")
                {
                    return Err(
                        "bogus window/showMessage emitted after client sent exit".to_string()
                    );
                }
            }
            Ok(())
        }),
        required_sometimes: vec![],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s7b_exit_broken_pipe_late_notif(
    max_preemptions: Option<usize>,
    allow_watchdog_early_exit: bool,
) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_shutdown(2)),
                ClientAction::WaitResponse(json!(2)),
            ],
            script: vec![ClientAction::Send(msg_exit()), ClientAction::ClosePipes],
            post_shutdown_notifs: vec![json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {"uri": URI_A, "diagnostics": []}
            })],
            allow_watchdog_early_exit,
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            if s.host_alive {
                return Err("host did not terminate".to_string());
            }
            if s.session.exited() && s.watchdog.exit_code == Some(0) {
                if s.host_exit_code != Some(0) {
                    return Err(format!(
                        "exit + client broken pipe + late server notification failed: got exit {:?}",
                        s.host_exit_code
                    ));
                }
                if s.editor_notifications
                    .iter()
                    .any(|n| n["method"] == "window/showMessage")
                {
                    return Err(
                        "bogus window/showMessage emitted after client sent exit".to_string()
                    );
                }
            }
            Ok(())
        }),
        required_sometimes: vec![],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

#[cfg(not(debug_assertions))]
fn spec_s8_multifile_scaling(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_did_open(URI_A, 1)),
                ClientAction::Send(msg_did_open(URI_B, 1)),
            ],
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_hover(json!(3), URI_B)),
                ClientAction::Send(msg_did_change(URI_A, 2, "def a := 2")),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec!["stale_response_suppressed", "fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

fn spec_s8_multifile_independent(max_preemptions: Option<usize>) -> Spec {
    Spec {
        cfg: SimConfig {
            setup: vec![
                ClientAction::Send(msg_init(1, false, false)),
                ClientAction::WaitResponse(json!(1)),
                ClientAction::Send(msg_initialized()),
                ClientAction::Send(msg_did_open(URI_A, 1)),
                ClientAction::Send(msg_did_open(URI_B, 1)),
            ],
            script: vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::Send(msg_hover(json!(3), URI_B)),
            ],
            ..Default::default()
        },
        always: Box::new(standard_always),
        at_quiescence: active_phase_quiescence(vec![json!(1), json!(2), json!(3)]),
        required_sometimes: vec!["fresh_response_before_edit"],
        max_preemptions,
        max_runs: 100_000,
        stop_on_first_violation: true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn dst_s1_edit_race() {
    let spec_unbounded = spec_s1_edit_race(None);
    let (full, dpor) = assert_full_matches_sleep_sets("S1_edit_race(unbounded)", &spec_unbounded);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_b2 = spec_s1_edit_race(Some(2));
    let (full2, dpor2) = assert_full_matches_sleep_sets("S1_edit_race(bound=2)", &spec_b2);
    assert!(full2.violation.is_none(), "{:?}", full2.violation);
    assert!(dpor2.violation.is_none(), "{:?}", dpor2.violation);
}

#[test]
fn dst_s2_cancel_and_crash() {
    let spec_unb = spec_s2_cancel_and_crash(None);
    assert_sleep_sets_complete("S2_cancel_and_crash(unbounded)", &spec_unb);
}

#[test]
fn dst_s3_fatal_inflight_race() {
    let spec = spec_s3_fatal_inflight_race(None);
    let (full, dpor) = assert_full_matches_sleep_sets("S3_fatal_inflight_race(unbounded)", &spec);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    // Verify Thread 2's lesson: replaying the Stage 1 S3 counterexample schedule
    // [0, 0, 0, 0, 1, 0, 0, 0, 0] on the fixed host shifts step count (9 -> 15 steps)
    // because HostLoop emits a synthetic didChange on Server(fileProgress fatal).
    let old_schedule = [0, 0, 0, 0, 1, 0, 0, 0, 0];
    let replayed = replay_schedule(&spec, &old_schedule)
        .expect("fixed host should recover from Stage 1 S3 counterexample schedule");
    eprintln!(
        "[S3_old_replay] old 9-step schedule shifted to {} steps and recovered cleanly",
        replayed.len()
    );
    assert!(replayed.len() > old_schedule.len());
}

#[test]
fn dst_s4_fatal_followup_and_double_crash() {
    let spec_unb = spec_s4_fatal_followup_and_double_crash(None);
    assert_sleep_sets_complete("S4_fatal_double_crash(unbounded)", &spec_unb);
}

#[test]
fn dst_s5_reopen_same_version_vs_stale_fatal() {
    // Open a.lean (v1), crash Worker 1 so stale fatal(v1) is sitting in backend_stdout,
    // and race stale fatal(v1) against didClose -> didOpen(v1) in every interleaving;
    // at quiescence, verify a follow-up hover(2) on the reopened document succeeds cleanly
    // and measure whether stale fatal(v1) causes a harmless no-op synthetic didChange.
    let mut init = SimState::new(SimConfig {
        setup: setup_open_a(false, false),
        script: vec![],
        max_worker_crashes: 1,
        worker_crash_uris: vec![0],
        ..Default::default()
    });
    init.step(ActorId::WorkerCrash(0));
    init.script = vec![
        ClientAction::Send(msg_did_close(URI_A)),
        ClientAction::Send(msg_did_open(URI_A, 1)),
    ]
    .into();
    init.script_pc = 0;
    for _ in 0..2 {
        init.step(ActorId::EditorSend);
    }

    let spec = Spec {
        cfg: (*init.cfg).clone(),
        always: Box::new(standard_always),
        at_quiescence: Box::new(|s: &SimState| {
            let mut followup = s.clone();
            followup.in_setup = true;
            followup.script = vec![
                ClientAction::Send(msg_hover(json!(2), URI_A)),
                ClientAction::WaitResponse(json!(2)),
                ClientAction::Send(msg_shutdown(99)),
                ClientAction::WaitResponse(json!(99)),
                ClientAction::Send(msg_exit()),
                ClientAction::CloseStdin,
            ]
            .into();
            followup.script_pc = 0;
            followup.run_to_quiescence_deterministic();
            if !followup.session.pending_ids().is_empty() {
                return Err(format!(
                    "stuck pending on follow-up hover after reopen: {:?}",
                    followup.session.pending_ids()
                ));
            }
            if !followup.editor_responses.contains_key("2") {
                return Err("follow-up hover(2) after reopen got no response".to_string());
            }
            if followup.host_alive || followup.host_exit_code != Some(0) {
                return Err(format!(
                    "teardown failed after reopen: alive={} exit={:?}",
                    followup.host_alive, followup.host_exit_code
                ));
            }
            Ok(())
        }),
        required_sometimes: vec!["stale_fatal_arrived_after_reopen"],
        max_preemptions: None,
        max_runs: 100_000,
        stop_on_first_violation: true,
    };

    let run_from = |mode: SearchMode| {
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
        let mut schedule = Vec::new();
        let mut trace = Vec::new();
        dfs(
            &spec,
            mode,
            init.clone(),
            None,
            0,
            Vec::new(),
            &mut schedule,
            &mut trace,
            &mut report,
        );
        report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        report
    };

    let full = run_from(SearchMode::Full);
    let dpor = run_from(SearchMode::SleepSets);
    let reduction = (1.0 - (dpor.runs as f64 / full.runs as f64)) * 100.0;
    eprintln!(
        "[S5_reopen_stale_fatal(unbounded)] Full: runs={} (q={}) depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
        full.runs,
        full.quiescent_runs,
        full.max_depth,
        full.complete,
        full.violation.is_some(),
        full.elapsed_ms,
        full.sometimes_hits
    );
    eprintln!(
        "[S5_reopen_stale_fatal(unbounded)] SleepSets: runs={} (q={}, pruned={}) reduction={:.1}% depth={} complete={} violated={} time={:.2}ms sometimes={:?}",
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
    assert!(full.complete && dpor.complete);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);
    assert_eq!(full.outcomes, dpor.outcomes);
    assert!(
        full.sometimes_hits
            .get("stale_fatal_arrived_after_reopen")
            .copied()
            .unwrap_or(0)
            > 0
    );
    assert!(
        dpor.sometimes_hits
            .get("stale_fatal_arrived_after_reopen")
            .copied()
            .unwrap_or(0)
            > 0
    );
}

#[test]
fn dst_s6a_unsupported_server_reqs() {
    let spec_single = spec_s6a_single_unsupported_reg(None);
    let (full, dpor) =
        assert_full_matches_sleep_sets("S6a_unsupported_reg(unbounded)", &spec_single);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_both = spec_s6a_unsupported_server_reqs(None);
    assert_sleep_sets_complete("S6a_unsupported_both(unbounded)", &spec_both);
}

#[test]
fn dst_s6b_supported_server_reqs() {
    let spec = spec_s6b_supported_server_reqs(None);
    let (full, dpor) =
        assert_full_matches_sleep_sets("S6b_supported_server_reqs(unbounded)", &spec);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);
}

#[test]
fn dst_s7a_watchdog_crash_pending() {
    let spec_b1 = spec_s7a_watchdog_crash_pending(Some(1));
    let (full, dpor) =
        assert_full_matches_sleep_sets("S7a_watchdog_crash_pending(bound=1)", &spec_b1);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    let spec_unb = spec_s7a_watchdog_crash_pending(None);
    assert_sleep_sets_complete("S7a_watchdog_crash_pending(unbounded)", &spec_unb);
}

#[test]
fn dst_s7b_exit_vs_watchdog_early_exit() {
    let spec_b1 = spec_s7b_exit_vs_watchdog_early_exit(Some(1));
    let (full_b1, dpor_b1) =
        assert_full_matches_sleep_sets("S7b_exit_vs_early_exit(bound=1)", &spec_b1);
    assert!(full_b1.violation.is_none(), "{:?}", full_b1.violation);
    assert!(dpor_b1.violation.is_none(), "{:?}", dpor_b1.violation);

    let spec_unb = spec_s7b_exit_vs_watchdog_early_exit(None);
    assert_sleep_sets_complete("S7b_exit_vs_early_exit(unbounded)", &spec_unb);

    let spec_pipe_early_b1 = spec_s7b_exit_broken_pipe_late_notif(Some(1), true);
    let (full_pe, dpor_pe) = assert_full_matches_sleep_sets(
        "S7b_exit_broken_pipe_early_exit(bound=1)",
        &spec_pipe_early_b1,
    );
    assert!(full_pe.violation.is_none());
    assert!(dpor_pe.violation.is_none());

    let spec_pipe_early_unb = spec_s7b_exit_broken_pipe_late_notif(None, true);
    assert_sleep_sets_complete(
        "S7b_exit_broken_pipe_early_exit(unbounded)",
        &spec_pipe_early_unb,
    );

    let spec_pipe = spec_s7b_exit_broken_pipe_late_notif(None, false);
    let (full_pipe, dpor_pipe) =
        assert_full_matches_sleep_sets("S7b_exit_broken_pipe_late_notif(unbounded)", &spec_pipe);
    assert!(full_pipe.violation.is_none(), "{:?}", full_pipe.violation);
    assert!(dpor_pipe.violation.is_none(), "{:?}", dpor_pipe.violation);
}

#[test]
fn dst_s8_multifile_scaling() {
    let spec_indep = spec_s8_multifile_independent(None);
    let (full, dpor) =
        assert_full_matches_sleep_sets("S8a_multifile_indep(unbounded)", &spec_indep);
    assert!(full.violation.is_none(), "{:?}", full.violation);
    assert!(dpor.violation.is_none(), "{:?}", dpor.violation);

    // Keep S8b (77k runs) fast in debug builds; run full S8b under release benchmarks.
    #[cfg(not(debug_assertions))]
    {
        let spec_edit = spec_s8_multifile_scaling(None);
        assert_sleep_sets_complete("S8b_multifile_with_edit(unbounded)", &spec_edit);
    }
}

#[test]
fn edit_race_shrinks_edits_and_default_schedule_without_changing_failure() {
    let mut spec = spec_s1_edit_race(None);
    spec.cfg
        .script
        .push(ClientAction::Send(msg_did_change(URI_A, 3, "def a := 3")));
    spec.at_quiescence = Box::new(|state| {
        if state.editor_doc_revisions[URI_A] > 1 {
            Err("edit failure".into())
        } else {
            Err("unrelated".into())
        }
    });
    let failure = explore(&spec, SearchMode::Full).violation.unwrap();
    assert_eq!(failure.reason, "edit failure");
    assert!(failure.at_quiescence);
    assert_eq!(failure.kept_edits, [1]);
    assert!(failure.schedule.is_empty());
    spec.cfg.script.pop();
    let (reason, trace) = replay_schedule(&spec, &failure.schedule).unwrap_err();
    assert_eq!(reason, failure.reason);
    assert_eq!(trace, failure.trace);
}

#[test]
fn edit_race_retains_necessary_interleaving() {
    let mut spec = spec_s1_edit_race(None);
    spec.always = Box::new(|state| {
        if state.editor_doc_revisions[URI_A] > 1
            && state.sometimes.contains("fresh_response_before_edit")
        {
            Err("early reply".into())
        } else {
            Ok(())
        }
    });
    let failure = explore(&spec, SearchMode::SleepSets).violation.unwrap();
    assert_eq!(failure.reason, "early reply");
    assert!(!failure.at_quiescence);
    assert!(!failure.schedule.is_empty());
    assert_eq!(failure.kept_edits, [1]);
    let (reason, trace) = replay_schedule(&spec, &failure.schedule).unwrap_err();
    assert_eq!(reason, failure.reason);
    assert_eq!(trace, failure.trace);
    for i in 0..failure.schedule.len() {
        let mut shorter = failure.schedule.clone();
        shorter.remove(i);
        assert!(replay_schedule(&spec, &shorter).is_ok());
    }
}
