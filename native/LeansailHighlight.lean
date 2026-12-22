import Lean.Server.References

open Lean Lean.Server

def indexedModuleName? (modules : Array EffectiveImport) (index : ModuleIdx) : Option Name :=
  modules[index.toNat]?.map (·.module)

theorem indexedModuleName?_eq (modules : Array EffectiveImport) (index : ModuleIdx) :
    indexedModuleName? modules index = (modules.map (·.module))[index]? := by
  change modules[index.toNat]?.map (·.module) = (modules.map (·.module))[index.toNat]?
  simp

def indexedIdentOf (ci : Elab.ContextInfo) (info : Elab.Info) : Option (Lsp.RefIdent × Bool) := do
  let moduleFor (name : Name) : Option Name := do
    let some index := ci.env.getModuleIdxFor? name
      | ci.env.header.mainModule
    indexedModuleName? ci.env.header.modules index
  match info with
  | .ofTermInfo ti => match ti.expr with
    | .const name .. =>
      some (Lsp.RefIdent.const (← moduleFor name).toString name.toString, ti.isBinder)
    | .fvar id =>
      some (Lsp.RefIdent.fvar ci.env.header.mainModule.toString id.name.toString, ti.isBinder)
    | _ => none
  | .ofFieldInfo fi =>
    some (Lsp.RefIdent.const (← moduleFor fi.projName).toString fi.projName.toString, false)
  | .ofOptionInfo oi =>
    some (Lsp.RefIdent.const (← moduleFor oi.declName).toString oi.declName.toString, false)
  | .ofDocElabInfo dei =>
    some (Lsp.RefIdent.const (← moduleFor dei.name).toString dei.name.toString, false)
  | _ => none

theorem indexedIdentOf_eq (ci : Elab.ContextInfo) (info : Elab.Info) :
    indexedIdentOf ci info = identOf ci info := by
  cases info <;> simp only [indexedIdentOf, identOf, getModuleContainingDecl?,
    indexedModuleName?_eq, Environment.allImportedModuleNames, EnvironmentHeader.moduleNames] <;> rfl

def indexedFindReferences (text : FileMap) (trees : Array Elab.InfoTree) : Array Reference :=
  Id.run <| StateT.run' (s := #[]) do
  for tree in trees do
    tree.visitM' (postNode := fun ci info _ => do
      let some (ident, isBinder) := indexedIdentOf ci info
        | return
      let some range := info.range?
        | return
      if info.stx.getHeadInfo matches .original .. then
        modify (·.push { ident, range := range.toLspRange text, stx := info.stx, ci, info, isBinder }))
  get

theorem indexedFindReferences_eq (text : FileMap) (trees : Array Elab.InfoTree) :
    indexedFindReferences text trees = findReferences text trees := by
  unfold indexedFindReferences findReferences
  simp only [indexedIdentOf_eq]
  rfl

def indexedModuleRefs (text : FileMap) (trees : Array Elab.InfoTree) : ModuleRefs := Id.run do
  let refs := indexedFindReferences text trees
  let refs := dedupReferences (combineIdents trees refs)
  return refs.foldl (init := Std.TreeMap.empty) fun map ref => map.addRef ref

theorem indexedModuleRefs_eq (text : FileMap) (trees : Array Elab.InfoTree) :
    indexedModuleRefs text trees = findModuleRefs text trees := by
  unfold indexedModuleRefs findModuleRefs
  rw [indexedFindReferences_eq]
  rfl

