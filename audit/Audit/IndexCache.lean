import Leanassay
import LeanRustGen.Embed.leansail.h5908412676dfb98b.model

-- Test both outcomes without discarding samples where the cache fields differ.
private theorem cacheValid_iff_matches (cachedFiles files : String)
    (cachedVersion version : UInt64) (cachedToolchain toolchain cachedPayload payload : String) :
    model.cacheValid cachedFiles files cachedVersion version cachedToolchain toolchain
        cachedPayload payload = true ↔
      cachedFiles = files ∧ cachedVersion = version ∧ cachedToolchain = toolchain ∧
        cachedPayload = payload := by
  constructor
  · intro valid
    exact ⟨model.valid_requires_current_files _ _ _ _ _ _ _ _ valid,
      model.valid_requires_current_version _ _ _ _ _ _ _ _ valid,
      model.valid_requires_current_toolchain _ _ _ _ _ _ _ _ valid,
      model.valid_requires_current_payload _ _ _ _ _ _ _ _ valid⟩
  · rintro ⟨rfl, rfl, rfl, rfl⟩
    apply model.matching_cache_is_valid

#assay model.cacheValid using cacheValid_iff_matches model.matching_cache_is_valid
