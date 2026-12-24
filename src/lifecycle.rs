leanfran::lean! {
    pub mod model;
    r#"
    inductive Phase where
      | fresh | initializing | ready | running | stopping | stopped | exited
      deriving DecidableEq, Repr

    inductive Event where
      | initialize | initializeOk | initializeError | initialized
      | request | shutdown | shutdownOk | shutdownError | exit
      deriving DecidableEq, Repr

    def transition (phase : Phase) (event : Event) : Option Phase :=
      match phase, event with
      | _, .exit => some .exited
      | .fresh, .initialize => some .initializing
      | .initializing, .initializeOk => some .ready
      | .initializing, .initializeError => some .fresh
      | .ready, .initialized => some .running
      | .running, .request => some .running
      | .running, .shutdown => some .stopping
      | .stopping, .shutdownOk => some .stopped
      | .stopping, .shutdownError => some .running
      | _, _ => none

    theorem exit_is_always_accepted (phase : Phase) :
        transition phase .exit = some .exited := by
      cases phase <;> rfl

    theorem exited_is_terminal (event : Event) :
        transition .exited event = some .exited ∨ transition .exited event = none := by
      cases event <;> simp [transition]

    theorem running_has_a_valid_predecessor (phase : Phase) (event : Event) :
        transition phase event = some .running ↔
        (phase = .ready ∧ event = .initialized) ∨
        (phase = .running ∧ event = .request) ∨
        (phase = .stopping ∧ event = .shutdownError) := by
      cases phase <;> cases event <;> simp_all [transition]

    theorem requests_require_running (phase : Phase) :
        (transition phase .request).isSome = true ↔ phase = .running := by
      cases phase <;> simp [transition]

    theorem initializing_iff_initialize (phase : Phase) (event : Event) :
        transition phase event = some .initializing ↔ phase = .fresh ∧ event = .initialize := by
      cases phase <;> cases event <;> simp [transition]

    theorem ready_iff_initialize_success (phase : Phase) (event : Event) :
        transition phase event = some .ready ↔ phase = .initializing ∧ event = .initializeOk := by
      cases phase <;> cases event <;> simp [transition]

    theorem fresh_iff_initialize_failure (phase : Phase) (event : Event) :
        transition phase event = some .fresh ↔ phase = .initializing ∧ event = .initializeError := by
      cases phase <;> cases event <;> simp [transition]

    theorem stopping_iff_shutdown (phase : Phase) (event : Event) :
        transition phase event = some .stopping ↔ phase = .running ∧ event = .shutdown := by
      cases phase <;> cases event <;> simp [transition]

    theorem stopped_iff_shutdown_success (phase : Phase) (event : Event) :
        transition phase event = some .stopped ↔ phase = .stopping ∧ event = .shutdownOk := by
      cases phase <;> cases event <;> simp [transition]

    theorem exited_iff_exit (phase : Phase) (event : Event) :
        transition phase event = some .exited ↔ event = .exit := by
      cases phase <;> cases event <;> simp [transition]

    inductive RequestError where
      | notInitialized | invalid
      deriving DecidableEq, Repr

    def requestError (phase : Phase) (event : Event) : RequestError :=
      match event, phase with
      | .initialize, _ => .invalid
      | _, .fresh => .notInitialized
      | _, .initializing => .notInitialized
      | _, .ready => .notInitialized
      | _, _ => .invalid

    theorem repeated_initialize_is_invalid (phase : Phase) :
        requestError phase .initialize = .invalid := by
      cases phase <;> rfl

    theorem not_initialized_iff_early_request (phase : Phase) (event : Event) :
        requestError phase event = .notInitialized ↔
        event ≠ .initialize ∧ (phase = .fresh ∨ phase = .initializing ∨ phase = .ready) := by
      cases phase <;> cases event <;> simp [requestError]

    def notificationAccepted (phase : Phase) : Bool :=
      match phase with
      | .running => true
      | _ => false

    theorem notifications_require_running (phase : Phase) :
        notificationAccepted phase = true ↔ phase = .running := by
      cases phase <;> simp [notificationAccepted]

    def clientResponseAccepted (phase : Phase) : Bool :=
      match phase with
      | .running => true
      | .stopping => true
      | .stopped => true
      | _ => false

    theorem client_responses_require_active_session (phase : Phase) :
        clientResponseAccepted phase = true ↔
        phase = .running ∨ phase = .stopping ∨ phase = .stopped := by
      cases phase <;> simp [clientResponseAccepted]

    def responseEvent (initialization success : Bool) : Event :=
      if initialization then
        if success then .initializeOk else .initializeError
      else
        if success then .shutdownOk else .shutdownError

    theorem initialize_response_completes_initialization (success : Bool) :
        transition .initializing (responseEvent true success) =
        some (if success then .ready else .fresh) := by
      cases success <;> rfl

    theorem shutdown_response_completes_shutdown (success : Bool) :
        transition .stopping (responseEvent false success) =
        some (if success then .stopped else .running) := by
      cases success <;> rfl
    "#
}
