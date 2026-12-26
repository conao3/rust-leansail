module

public import Lean.Data.Json

public section

open Lean

private initialize traceDisabled : IO.Ref Bool ← IO.mkRef false

/-- Records one event. The first failure disables tracing for this process. -/
def leansailTrace (event : String) (detail : String := "") : IO Unit := do
  let some path ← IO.getEnv "LEANSAIL_TRACE" | return
  if path.isEmpty || (← traceDisabled.get) then
    return
  try
    let ns ← IO.monoNanosNow
    let pid ← IO.Process.getPID
    let stream ← IO.FS.Handle.mk s!"{path}.{pid}.jsonl" .append
    stream.putStrLn (Json.mkObj [
      ("event", toJson event), ("detail", toJson detail),
      ("ns", toJson ns), ("pid", toJson pid.toNat)]).compress
    stream.flush
  catch error =>
    unless ← traceDisabled.swap true do
      try IO.eprintln s!"leansail-backend: disabling trace {path}: {error}" catch _ => pure ()
