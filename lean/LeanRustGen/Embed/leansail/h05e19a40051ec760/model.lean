namespace model

def restartWorker (crashed opened request : Bool) : Bool :=
  crashed && opened && request

inductive ResponseDecision where
  | forward | cancelled | modified
  deriving DecidableEq, Repr

def responseDecision (cancelled sameVersion : Bool) : ResponseDecision :=
  if cancelled then .cancelled else if sameVersion then .forward else .modified

inductive FatalDecision where
  | ignore | markCrashed | restartNow
  deriving DecidableEq, Repr

def fatalDecision (matchesVersion hasPending : Bool) : FatalDecision :=
  if !matchesVersion then .ignore
  else if hasPending then .restartNow
  else .markCrashed

theorem cancelled_response_is_rejected (sameVersion : Bool) :
    responseDecision true sameVersion = .cancelled := by
  rfl

theorem stale_response_is_rejected : responseDecision false false = .modified := by
  rfl

theorem forwarded_response_is_current (cancelled sameVersion : Bool)
    (h : responseDecision cancelled sameVersion = .forward) :
    cancelled = false ∧ sameVersion = true := by
  cases cancelled <;> cases sameVersion <;> simp_all [responseDecision]

theorem restart_requires_crash (opened request : Bool) :
    restartWorker false opened request = false := by
  simp [restartWorker]

theorem restart_requires_open_request (crashed opened request : Bool)
    (h : restartWorker crashed opened request = true) :
    opened = true ∧ request = true := by
  cases crashed <;> cases opened <;> cases request <;> simp_all [restartWorker]

theorem crashed_open_request_restarts : restartWorker true true true = true := by
  rfl

theorem stale_fatal_is_ignored (hasPending : Bool) :
    fatalDecision false hasPending = .ignore := by
  rfl

theorem idle_fatal_marks_crashed :
    fatalDecision true false = .markCrashed := by
  rfl

theorem pending_fatal_restarts_now :
    fatalDecision true true = .restartNow := by
  rfl

theorem restart_now_requires_match_and_pending (matchesVersion hasPending : Bool)
    (h : fatalDecision matchesVersion hasPending = .restartNow) :
    matchesVersion = true ∧ hasPending = true := by
  cases matchesVersion <;> cases hasPending <;> simp_all [fatalDecision]

inductive DocumentEvent where
  | opened | changed | closed | other
  deriving DecidableEq, Repr

inductive DocumentAction where
  | keep | record | forget
  deriving DecidableEq, Repr

def documentAction (event : DocumentEvent) (validVersion hasChanges : Bool) : DocumentAction :=
  match event with
  | .opened => if validVersion then .record else .keep
  | .changed => if validVersion && hasChanges then .record else .keep
  | .closed => .forget
  | .other => .keep

theorem recorded_iff_valid_update (event : DocumentEvent) (validVersion hasChanges : Bool) :
    documentAction event validVersion hasChanges = .record ↔
    validVersion = true ∧ (event = .opened ∨ event = .changed ∧ hasChanges = true) := by
  cases event <;> cases validVersion <;> cases hasChanges <;> simp [documentAction]

theorem forgotten_iff_closed (event : DocumentEvent) (validVersion hasChanges : Bool) :
    documentAction event validVersion hasChanges = .forget ↔ event = .closed := by
  cases event <;> cases validVersion <;> cases hasChanges <;> simp [documentAction]

end model
