//! The curated catalog of local models, loaded from configuration files.
//!
//! Nothing here is hardcoded in Rust: the built-in list ships as
//! [`assets/catalog.json`](../assets/catalog.json) (embedded at compile time),
//! and users can add their own entries — or override a built-in by reusing its
//! `id` — in `~/.oxen-harness/local-models.json`, which is merged in on every
//! read. Both files share one shape:
//!
//! ```json
//! {
//!   "schema_version": 1,
//!   "models": [
//!     {
//!       "id": "qwen3-8b",
//!       "display": "Qwen3 8B",
//!       "params": "8B",
//!       "repo": "bartowski/Qwen_Qwen3-8B-GGUF",
//!       "file": "Qwen_Qwen3-8B-Q4_K_M.gguf",
//!       "quant": "Q4_K_M",
//!       "approx_bytes": 5368709120,
//!       "context": 40960,
//!       "derive_quants": true,
//!       "note": "Strong all-rounder for an 8-12 GB machine."
//!     }
//!   ]
//! }
//! ```
//!
//! Only `id`, `repo`, and `file` are required in a user entry — `display`,
//! `params`, and `quant` are derived from the repo/filename when omitted.
//! `derive_quants` is opt-in: use it only when the repository publishes the
//! standard Q8-to-Q3 filename ladder. This keeps one-off/native formats such as
//! Bonsai's Q1/Q2 packs from advertising files that do not exist.
//!
//! A model published as a split GGUF names its first file in `file` and the
//! rest, in order, in `shards` (repo paths, folders included); `approx_bytes`
//! then covers every file. Such an entry never derives sibling quants.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Schema version for `local-models.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// A model the harness can download and run locally.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelSpec {
    /// Stable id used on the CLI and as the served model alias.
    pub id: String,
    /// Human-friendly name (defaults to the id).
    #[serde(default)]
    pub display: String,
    /// Parameter-count label, e.g. `8B`, `30B-A3B (MoE)` (derived if omitted).
    #[serde(default)]
    pub params: String,
    /// Hugging Face repository hosting the GGUF.
    pub repo: String,
    /// GGUF filename within the repo (the first file of a split GGUF).
    pub file: String,
    /// The further files of a split GGUF, in split order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shards: Vec<String>,
    /// Bytes of `approx_bytes` that llama.cpp streams from disk rather than
    /// loading (see [`crate::source::ModelRef::streamed_bytes`]).
    #[serde(default)]
    pub streamed_bytes: u64,
    /// A speculative-decoding drafter published beside the weights, as a repo
    /// path (e.g. `dflash-Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf`). Its bytes are
    /// included in `approx_bytes`.
    #[serde(default)]
    pub drafter: String,
    /// Quantization preset (parsed from the filename if omitted).
    #[serde(default)]
    pub quant: String,
    /// Approximate download size in bytes (for pre-download display).
    #[serde(default)]
    pub approx_bytes: u64,
    /// Native context window in tokens (0 = read it from the GGUF once local).
    #[serde(default)]
    pub context: u32,
    /// Derive the standard Q8-to-Q3 sibling filenames from `file`.
    #[serde(default)]
    pub derive_quants: bool,
    /// Measured KV-cache bytes per context token (0 = the planner's
    /// conservative default). Set it for a model whose cache is much smaller
    /// than that default, so the planner can serve it a usable window.
    #[serde(default)]
    pub kv_bytes_per_token: u64,
    /// A short "who is this for" note.
    #[serde(default)]
    pub note: String,
}

/// The payload both catalog files carry under their `schema_version`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    models: Vec<ModelSpec>,
}

/// The built-in catalog, embedded from `assets/catalog.json` at compile time so
/// it needs no network and no install step.
const BUILTIN_CATALOG_JSON: &str = include_str!("../assets/catalog.json");

/// Fill in the optional fields of a spec: display falls back to the id, and
/// quant/params are parsed from the filename/repo, so a minimal user entry
/// (`id` + `repo` + `file`) still renders and sizes sensibly.
fn normalize(mut spec: ModelSpec) -> ModelSpec {
    if spec.display.trim().is_empty() {
        spec.display = spec.id.clone();
    }
    if spec.quant.trim().is_empty() {
        spec.quant = crate::source::parse_quant(&spec.file).unwrap_or_default();
    }
    if spec.params.trim().is_empty() {
        spec.params = crate::source::parse_params(&spec.repo);
        if spec.params.is_empty() {
            spec.params = crate::source::parse_params(&spec.file);
        }
    }
    spec
}

/// The built-in models (parsed once). An unparseable embedded catalog is a
/// build defect — guarded by a test — so it degrades to empty rather than
/// panicking in a user's session.
fn builtins() -> &'static [ModelSpec] {
    static CACHE: OnceLock<Vec<ModelSpec>> = OnceLock::new();
    CACHE.get_or_init(|| {
        serde_json::from_str::<CatalogFile>(BUILTIN_CATALOG_JSON)
            .map(|f| f.models.into_iter().map(normalize).collect())
            .unwrap_or_default()
    })
}

/// The user's additions/overrides from `~/.oxen-harness/local-models.json`
/// (empty if the file is absent or unreadable — config is never a hard failure).
fn user_models() -> Vec<ModelSpec> {
    let Ok(path) = harness_config::paths::local_models_file() else {
        return Vec::new();
    };
    let (_, file) = harness_config::io::read_versioned::<CatalogFile>(&path);
    file.models.into_iter().map(normalize).collect()
}

/// The full model catalog: built-ins merged with the user's file at read time.
/// A user entry that reuses a built-in `id` replaces it; new ids append.
pub fn catalog() -> Vec<ModelSpec> {
    let mut out: Vec<ModelSpec> = builtins().to_vec();
    for user in user_models() {
        if user.id.trim().is_empty() || user.file.trim().is_empty() {
            continue; // an id-less or file-less entry can't be addressed or run
        }
        match out.iter_mut().find(|m| m.id == user.id) {
            Some(slot) => *slot = user,
            None => out.push(user),
        }
    }
    out
}

/// Look up a catalog model by id.
pub fn find(id: &str) -> Option<ModelSpec> {
    catalog().into_iter().find(|m| m.id == id)
}

/// The measured KV cost the catalog records for the weights at `origin`, if
/// any. Matched on repo + file, because an installed model carries its store
/// id rather than the catalog id it was pulled by.
pub fn kv_bytes_per_token(origin: &crate::source::Origin) -> Option<u64> {
    let (crate::source::Origin::HuggingFace { repo, file, .. }
    | crate::source::Origin::Oxen { repo, file, .. }) = origin;
    catalog()
        .into_iter()
        .find(|m| &m.repo == repo && &m.file == file)
        .map(|m| m.kv_bytes_per_token)
        .filter(|&kv| kv > 0)
}

/// The catalog's [`ModelRef`](crate::source::ModelRef) for an installed store
/// id, so weights placed by hand (no sidecar) still get their catalog facts.
pub fn ref_for_store_id(id: &str) -> Option<crate::source::ModelRef> {
    catalog().iter().flat_map(quant_refs).find(|r| r.id == id)
}

/// Standard sibling quants for entries that opt into filename derivation,
/// largest (best quality) first. The built-in bartowski Qwen3 repos publish all
/// of these; native and one-off formats leave `derive_quants` disabled.
const DERIVED_QUANTS: &[&str] = &["Q8_0", "Q6_K", "Q5_K_M", "Q4_K_M", "Q3_K_M"];

/// The installable [`ModelRef`](crate::source::ModelRef)s for a catalog model —
/// one per quant, with filenames derived from the spec's published file and
/// sizes scaled by bits-per-weight. Largest-first so quant auto-pick takes the
/// best that fits.
///
/// Exact-file mode is the safe default. Siblings are derived only when the spec
/// opts in, its filename carries the quant token, and that quant has sizing
/// metadata.
pub fn quant_refs(spec: &ModelSpec) -> Vec<crate::source::ModelRef> {
    use crate::fit;
    use crate::source::{slug, ModelRef, Origin};

    let make_ref = |quant: &str, file: String, size_bytes: u64| ModelRef {
        id: slug(&spec.repo, quant),
        display: if quant.is_empty() {
            spec.display.clone()
        } else {
            format!("{} · {quant}", spec.display)
        },
        params: spec.params.clone(),
        quant: quant.to_string(),
        context: spec.context,
        size_bytes,
        origin: Origin::HuggingFace {
            repo: spec.repo.to_string(),
            file,
            revision: "main".to_string(),
        },
        shards: spec.shards.clone(),
        streamed_bytes: spec.streamed_bytes,
        drafter: spec.drafter.clone(),
    };

    // Offer only the published file unless sibling derivation is explicitly
    // enabled and the filename has a safely replaceable quant token. A split
    // model's shard names don't follow a derivable ladder.
    if !spec.derive_quants
        || !spec.shards.is_empty()
        || spec.quant.is_empty()
        || !spec.file.contains(&spec.quant)
    {
        return vec![make_ref(&spec.quant, spec.file.clone(), spec.approx_bytes)];
    }

    let Some(ref_bpw) = fit::QUANTS
        .iter()
        .find(|q| q.name == spec.quant)
        .map(|q| q.bits_per_weight)
    else {
        return vec![make_ref(&spec.quant, spec.file.clone(), spec.approx_bytes)];
    };

    DERIVED_QUANTS
        .iter()
        .filter_map(|&name| {
            let bpw = fit::QUANTS.iter().find(|q| q.name == name)?.bits_per_weight;
            let file = spec.file.replace(&spec.quant, name);
            let size_bytes = if name == spec.quant {
                spec.approx_bytes
            } else {
                fit::scale_weight_bytes(spec.approx_bytes, ref_bpw, bpw)
            };
            Some(make_ref(name, file, size_bytes))
        })
        .collect()
}

/// The Hugging Face direct-download URL for a model's GGUF.
pub fn download_url(spec: &ModelSpec) -> String {
    format!(
        "https://huggingface.co/{}/resolve/main/{}?download=true",
        spec.repo, spec.file
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::with_temp_harness_dir;

    #[test]
    fn builtin_catalog_parses_with_unique_nonempty_ids() {
        let models = builtins();
        assert!(!models.is_empty(), "embedded catalog.json failed to parse");
        let mut seen = std::collections::HashSet::new();
        for m in models {
            assert!(!m.id.is_empty());
            assert!(seen.insert(m.id.clone()), "duplicate id: {}", m.id);
            assert!(m.file.ends_with(".gguf"));
            assert!(m.approx_bytes > 0);
            assert!(!m.display.is_empty());
            assert!(!m.quant.is_empty());
            if m.derive_quants {
                assert!(
                    m.file.contains(&m.quant),
                    "{} opts into quant derivation, but its file lacks {}",
                    m.id,
                    m.quant
                );
                assert!(
                    crate::fit::QUANTS.iter().any(|q| q.name == m.quant),
                    "{} derives siblings from unsized quant {}",
                    m.id,
                    m.quant
                );
            }
        }
    }

    #[test]
    fn find_resolves_known_ids() {
        with_temp_harness_dir(|| {
            assert_eq!(find("qwen3-8b").unwrap().params, "8B");
            assert!(find("nope").is_none());
        });
    }

    #[test]
    fn user_file_adds_and_overrides_models() {
        with_temp_harness_dir(|| {
            let path = harness_config::paths::local_models_file().unwrap();
            std::fs::write(
                &path,
                r#"{
                  "schema_version": 1,
                  "models": [
                    { "id": "my-model", "repo": "me/My-Model-GGUF",
                      "file": "My-Model-7B-Q5_K_M.gguf" },
                    { "id": "qwen3-8b", "display": "Qwen3 8B (patched)",
                      "repo": "someone/else", "file": "other-Q4_K_M.gguf",
                      "quant": "Q4_K_M" }
                  ]
                }"#,
            )
            .unwrap();

            // The addition appears, with display/quant/params derived.
            let added = find("my-model").expect("user model should be listed");
            assert_eq!(added.display, "my-model");
            assert_eq!(added.quant, "Q5_K_M");
            assert_eq!(added.params, "7B");
            assert_eq!(
                quant_refs(&added).len(),
                1,
                "custom entries must not invent sibling filenames"
            );

            // The override replaces the built-in (no duplicate id).
            let cat = catalog();
            assert_eq!(cat.iter().filter(|m| m.id == "qwen3-8b").count(), 1);
            assert_eq!(find("qwen3-8b").unwrap().display, "Qwen3 8B (patched)");

            // Built-ins stay present alongside user entries.
            assert!(find("qwen3-0.6b").is_some());
        });
    }

    #[test]
    fn absent_or_garbage_user_file_reads_as_builtins() {
        with_temp_harness_dir(|| {
            assert_eq!(catalog().len(), builtins().len());
            let path = harness_config::paths::local_models_file().unwrap();
            std::fs::write(&path, "not json{{").unwrap();
            assert_eq!(catalog().len(), builtins().len());
        });
    }

    #[test]
    fn derived_quants_all_have_a_bits_per_weight_in_fit() {
        // quant_refs() sizes each offered quant by looking it up in fit::QUANTS;
        // a derived quant missing there would be silently dropped. Guard the
        // invariant so renaming a quant fails loudly here instead.
        for name in DERIVED_QUANTS {
            assert!(
                crate::fit::QUANTS.iter().any(|q| &q.name == name),
                "DERIVED_QUANTS has `{name}`, absent from fit::QUANTS"
            );
        }
    }

    #[test]
    fn quant_refs_derive_a_ladder_when_the_filename_carries_the_quant() {
        with_temp_harness_dir(|| {
            let spec = find("qwen3-8b").unwrap();
            let refs = quant_refs(&spec);
            assert_eq!(refs.len(), DERIVED_QUANTS.len());
            // Largest-first, and the published quant keeps its exact size.
            assert_eq!(refs[0].quant, "Q8_0");
            let published = refs.iter().find(|r| r.quant == spec.quant).unwrap();
            assert_eq!(published.size_bytes, spec.approx_bytes);
        });
    }

    #[test]
    fn a_measured_kv_cost_is_found_by_the_weights_origin() {
        use crate::source::Origin;
        let origin = |repo: &str, file: &str| Origin::HuggingFace {
            repo: repo.to_string(),
            file: file.to_string(),
            revision: "main".to_string(),
        };
        with_temp_harness_dir(|| {
            let inkling = find("inkling-2-mini").expect("Inkling 2 Mini should be built in");
            assert_eq!(
                kv_bytes_per_token(&origin(&inkling.repo, &inkling.file)),
                Some(40 * 1024)
            );
            // An entry without a measurement, and weights the catalog has
            // never heard of, both fall back to the planner's default.
            let gemma = find("gemma-4-26b-a4b-q3").expect("built in");
            assert_eq!(kv_bytes_per_token(&origin(&gemma.repo, &gemma.file)), None);
            assert_eq!(kv_bytes_per_token(&origin("someone/else", "x.gguf")), None);
        });
    }

    #[test]
    fn bonsai_27b_entries_match_the_published_mainline_ggufs() {
        with_temp_harness_dir(|| {
            let binary = find("bonsai-27b").expect("1-bit Bonsai 27B should be built in");
            assert_eq!(binary.repo, "prism-ml/Bonsai-27B-gguf");
            assert_eq!(binary.file, "Bonsai-27B-Q1_0.gguf");
            assert_eq!(binary.quant, "Q1_0");
            assert_eq!(binary.approx_bytes, 3_803_452_480);
            assert_eq!(binary.context, 262_144);
            let binary_refs = quant_refs(&binary);
            assert_eq!(binary_refs.len(), 1);
            assert_eq!(binary_refs[0].size_bytes, binary.approx_bytes);

            let ternary =
                find("ternary-bonsai-27b").expect("ternary Bonsai 27B should be built in");
            assert_eq!(ternary.repo, "prism-ml/Ternary-Bonsai-27B-gguf");
            assert_eq!(ternary.file, "Ternary-Bonsai-27B-Q2_g64.gguf");
            assert_eq!(ternary.quant, "Q2_G64");
            assert_eq!(ternary.approx_bytes, 7_585_330_240);
            assert_eq!(ternary.context, 262_144);
            let ternary_refs = quant_refs(&ternary);
            assert_eq!(ternary_refs.len(), 1);
            assert_eq!(ternary_refs[0].size_bytes, ternary.approx_bytes);
        });
    }

    #[test]
    fn october_2026_agent_models_match_the_published_ggufs() {
        // (id, repo, file, quant, exact bytes on the hub) — checked against the
        // Hugging Face tree API. The Q3/IQ3 builds are the 24 GB tier.
        let expected = [
            (
                "gpt-oss-20b",
                "ggml-org/gpt-oss-20b-GGUF",
                "gpt-oss-20b-MXFP4.gguf",
                "MXFP4",
                12_109_566_624,
            ),
            (
                "gemma-4-26b-a4b",
                "bartowski/google_gemma-4-26B-A4B-it-GGUF",
                "google_gemma-4-26B-A4B-it-Q4_K_M.gguf",
                "Q4_K_M",
                17_035_039_872,
            ),
            (
                "qwen3.8-27b",
                "unsloth/Qwen3.8-27B-GGUF",
                "Qwen3.8-27B-UD-Q4_K_M.gguf",
                "Q4_K_M",
                16_464_440_224,
            ),
            (
                "qwen3.6-35b-a3b",
                "unsloth/Qwen3.6-35B-A3B-GGUF",
                "Qwen3.6-35B-A3B-UD-IQ4_XS.gguf",
                "IQ4_XS",
                17_730_509_792,
            ),
            (
                "flint-40b-a2.5b",
                "RecursiveSI/flint-int4-gguf",
                "flint-int4-q4_1.gguf",
                "Q4_1",
                25_992_966_976,
            ),
            (
                "flint-40b-a2.5b-q2",
                "unsloth/flint-GGUF",
                "flint-preview-UD-Q2_K_XL.gguf",
                "Q2_K_XL",
                13_562_207_680,
            ),
            (
                "inkling-2-mini",
                "ggml-org/Inkling-2-Mini-GGUF",
                "Inkling-2-Mini-IQ4_NL.gguf",
                "IQ4_NL",
                17_627_940_768,
            ),
            (
                "lfm2.5-24b-a2b",
                "LiquidAI/LFM2.5-24B-A2B-GGUF",
                "LFM2.5-24B-A2B-QAD-Q4_0.gguf",
                "Q4_0",
                13_578_190_880,
            ),
            (
                "glm-4.7-flash-iq3",
                "unsloth/GLM-4.7-Flash-GGUF",
                "GLM-4.7-Flash-UD-IQ3_XXS.gguf",
                "IQ3_XXS",
                12_907_368_800,
            ),
            (
                "gemma-4-26b-a4b-q3",
                "unsloth/gemma-4-26B-A4B-it-GGUF",
                "gemma-4-26B-A4B-it-UD-Q3_K_M.gguf",
                "Q3_K_M",
                12_728_497_888,
            ),
            (
                "qwen3.8-27b-iq3",
                "unsloth/Qwen3.8-27B-GGUF",
                "Qwen3.8-27B-UD-IQ3_S.gguf",
                "IQ3_S",
                12_040_883_104,
            ),
            (
                "qwen3.6-35b-a3b-iq3",
                "unsloth/Qwen3.6-35B-A3B-GGUF",
                "Qwen3.6-35B-A3B-UD-IQ3_XXS.gguf",
                "IQ3_XXS",
                13_211_155_424,
            ),
            (
                "glm-4.7-flash",
                "unsloth/GLM-4.7-Flash-GGUF",
                "GLM-4.7-Flash-IQ4_XS.gguf",
                "IQ4_XS",
                16_271_360_352,
            ),
        ];
        with_temp_harness_dir(|| {
            for (id, repo, file, quant, bytes) in expected {
                let spec = find(id).unwrap_or_else(|| panic!("{id} should be built in"));
                assert_eq!(spec.repo, repo, "{id}");
                assert_eq!(spec.file, file, "{id}");
                assert_eq!(spec.quant, quant, "{id}");
                assert_eq!(spec.approx_bytes, bytes, "{id}");
                assert_eq!(
                    crate::source::parse_quant(file).as_deref(),
                    Some(quant),
                    "{id}: HF-search listings must label the file with its quant"
                );
                // Unsloth's dynamic (UD-) builds have no regular sibling ladder,
                // so only the bartowski repos may derive other quants.
                let refs = quant_refs(&spec);
                if spec.derive_quants {
                    assert!(repo.starts_with("bartowski/"), "{id}");
                    assert!(refs.len() > 1, "{id}");
                } else {
                    assert_eq!(refs.len(), 1, "{id}");
                    assert_eq!(refs[0].size_bytes, bytes, "{id}");
                }
            }
        });
    }

    #[test]
    fn muse_glimmer_entries_match_the_published_ggufs() {
        with_temp_harness_dir(|| {
            let base = find("muse-glimmer-30b").expect("Muse Glimmer 30B should be built in");
            assert_eq!(base.repo, "meta-models/Muse-Glimmer-30B-GGUF");
            assert_eq!(base.file, "Muse-Glimmer-30B-KQuant-17GB-Q4_K_M.gguf");
            assert_eq!(base.quant, "Q4_K_M");
            assert_eq!(base.approx_bytes, 16_756_683_904);
            assert_eq!(base.context, 131_072);
            // The repo publishes no sibling quant ladder — only the exact file.
            let base_refs = quant_refs(&base);
            assert_eq!(base_refs.len(), 1);
            assert_eq!(base_refs[0].size_bytes, base.approx_bytes);

            let xl = find("muse-glimmer-30b-xl").expect("Q4_K_XL variant should be built in");
            assert_eq!(xl.repo, "meta-models/Muse-Glimmer-30B-GGUF");
            assert_eq!(xl.file, "Muse-Glimmer-30B-KQuant-Dynamic-Q4_K_XL.gguf");
            assert_eq!(xl.quant, "Q4_K_XL");
            assert_eq!(xl.approx_bytes, 19_653_960_832);
            assert_eq!(xl.context, 131_072);
            let xl_refs = quant_refs(&xl);
            assert_eq!(xl_refs.len(), 1);
            assert_eq!(xl_refs[0].size_bytes, xl.approx_bytes);
            // Q4_K_XL must be a recognized quant token so HF-search listings of
            // this repo label the file correctly.
            assert_eq!(
                crate::source::parse_quant(&xl.file).as_deref(),
                Some("Q4_K_XL")
            );

            // The two entries share a repo but must resolve to distinct store
            // slugs, or the downloads would overwrite each other on disk.
            assert_ne!(base_refs[0].id, xl_refs[0].id);
        });
    }

    #[test]
    fn muse_glimmer_1_5_entry_matches_the_published_ggufs() {
        with_temp_harness_dir(|| {
            let spec = find("muse-glimmer-1.5-30b").expect("Muse Glimmer 1.5 should be built in");
            assert_eq!(spec.repo, "meta-models/Muse-Glimmer-1.5-30B-GGUF");
            assert_eq!(spec.file, "Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf");
            assert_eq!(spec.quant, "Q4_K");
            assert_eq!(spec.context, 1_048_576);
            // Weights (15,686,273,440) plus the DFlash-2 drafter (1,883,980,192).
            assert_eq!(spec.approx_bytes, 17_570_253_632);
            assert_eq!(spec.drafter, "dflash-Muse-Glimmer-1.5-30B-INT4-Q4_K.gguf");

            // The repo publishes no sibling quant ladder — only the exact file.
            let refs = quant_refs(&spec);
            assert_eq!(refs.len(), 1);
            assert_eq!(refs[0].size_bytes, spec.approx_bytes);
            assert_eq!(refs[0].drafter, spec.drafter);
            assert!(
                refs[0].drafter_url().is_some(),
                "the drafter must be fetched alongside the weights"
            );

            // Q4_K (the bare K-quant, not Q4_K_M/S) must parse so HF-search
            // listings of this repo label the file correctly.
            assert_eq!(
                crate::source::parse_quant(&spec.file).as_deref(),
                Some("Q4_K")
            );
            // The drafter and vision projector are auxiliary, never standalone
            // models in a picker.
            assert!(crate::source::is_auxiliary_gguf(&spec.drafter));

            // 1M context is only usable because the KV cache is tiny (39 of 52
            // layers are sliding-window); the planner needs the measured cost
            // or it plans an ~8K window, smaller than the harness's own prompt.
            assert!(spec.kv_bytes_per_token > 0);
        });
    }

    #[test]
    fn qwen4_entries_match_the_published_split_ggufs() {
        // (id, quant folder, weights bytes); every quant's second file is the
        // same 11.5 GB IQ4_NL n-gram table.
        const TABLE: u64 = 11_520_258_240;
        let expected = [
            ("qwen4-35b-a3b", "UD-Q4_K_M", "Q4_K_M", 23_664_328_800),
            ("qwen4-35b-a3b-iq2", "UD-IQ2_XXS", "IQ2_XXS", 11_876_524_128),
        ];
        with_temp_harness_dir(|| {
            let mut ids = Vec::new();
            for (id, folder, quant, weights) in expected {
                let spec = find(id).unwrap_or_else(|| panic!("{id} should be built in"));
                assert_eq!(spec.repo, "unsloth/Qwen4-35B-A3B-GGUF", "{id}");
                let stem = format!("{folder}/Qwen4-35B-A3B-{folder}");
                assert_eq!(spec.file, format!("{stem}-00001-of-00002.gguf"), "{id}");
                assert_eq!(
                    spec.shards,
                    vec![format!("{stem}-00002-of-00002.gguf")],
                    "{id}"
                );
                assert_eq!(spec.quant, quant, "{id}");
                assert_eq!(spec.approx_bytes, weights + TABLE, "{id}");
                assert_eq!(spec.context, 1_048_576, "{id}");
                assert!(
                    spec.kv_bytes_per_token > 0,
                    "{id}: 1M context needs its real KV cost"
                );

                let refs = quant_refs(&spec);
                assert_eq!(refs.len(), 1, "{id}: a split model derives no siblings");
                assert_eq!(refs[0].shards, spec.shards, "{id}");
                assert_eq!(refs[0].size_bytes, spec.approx_bytes, "{id}");
                assert_eq!(
                    spec.streamed_bytes, TABLE,
                    "{id}: the table is read from disk"
                );
                assert_eq!(refs[0].resident_bytes(), weights, "{id}");
                assert!(refs[0].shard_urls()[0].contains(&format!("/resolve/main/{folder}/")));
                ids.push(refs[0].id.clone());
            }
            assert_ne!(ids[0], ids[1], "the two builds must not share store files");
            // Hand-placed weights (no sidecar) still find their catalog entry.
            let found = ref_for_store_id(&ids[0]).expect("store id maps back");
            assert_eq!(found.streamed_bytes, 11_520_258_240);
            assert!(ref_for_store_id("not-a-catalog-model").is_none());
        });
    }

    #[test]
    fn a_split_spec_never_derives_sibling_quants() {
        let spec = normalize(ModelSpec {
            id: "split".into(),
            display: String::new(),
            params: String::new(),
            repo: "bartowski/split-GGUF".into(),
            file: "split-Q4_K_M-00001-of-00002.gguf".into(),
            shards: vec!["split-Q4_K_M-00002-of-00002.gguf".into()],
            streamed_bytes: 0,
            drafter: String::new(),
            quant: "Q4_K_M".into(),
            approx_bytes: 42,
            context: 0,
            derive_quants: true,
            kv_bytes_per_token: 0,
            note: String::new(),
        });
        let refs = quant_refs(&spec);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].shards, spec.shards);
    }

    #[test]
    fn quant_refs_fall_back_to_a_single_file_without_a_quant_token() {
        let spec = normalize(ModelSpec {
            id: "custom".into(),
            display: String::new(),
            params: String::new(),
            repo: "me/custom".into(),
            file: "custom-model.gguf".into(),
            quant: String::new(),
            approx_bytes: 42,
            context: 0,
            derive_quants: false,
            kv_bytes_per_token: 0,
            shards: Vec::new(),
            streamed_bytes: 0,
            drafter: String::new(),
            note: String::new(),
        });
        let refs = quant_refs(&spec);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].size_bytes, 42);
        match &refs[0].origin {
            crate::source::Origin::HuggingFace { file, .. } => {
                assert_eq!(file, "custom-model.gguf")
            }
            other => panic!("unexpected origin {other:?}"),
        }
    }

    #[test]
    fn quant_refs_do_not_derive_from_an_unsized_quant() {
        let spec = ModelSpec {
            id: "experimental".into(),
            display: "Experimental".into(),
            params: "7B".into(),
            repo: "me/experimental".into(),
            file: "experimental-NATIVE_1.gguf".into(),
            quant: "NATIVE_1".into(),
            approx_bytes: 42,
            context: 0,
            derive_quants: true,
            kv_bytes_per_token: 0,
            shards: Vec::new(),
            streamed_bytes: 0,
            drafter: String::new(),
            note: String::new(),
        };

        let refs = quant_refs(&spec);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].quant, "NATIVE_1");
        assert_eq!(refs[0].size_bytes, 42);
    }

    #[test]
    fn download_url_points_at_hugging_face() {
        with_temp_harness_dir(|| {
            let spec = find("qwen3-0.6b").unwrap();
            let url = download_url(&spec);
            assert!(url.starts_with(
                "https://huggingface.co/bartowski/Qwen_Qwen3-0.6B-GGUF/resolve/main/"
            ));
            assert!(url.contains("Qwen_Qwen3-0.6B-Q4_K_M.gguf"));
        });
    }
}
