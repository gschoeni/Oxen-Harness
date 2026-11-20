//! Estimating whether a model will run on the detected hardware, and picking the
//! best quantization that fits.
//!
//! The math is intentionally conservative: it's far better to label a model
//! "tight" (or steer the user to a smaller quant) than to let `llama-server`
//! crash on load. Footprint = weight bytes + KV cache for the *served* context +
//! a fixed runtime/compute overhead. We size against [`HardwareProfile::usable_budget`].

use serde::Serialize;

use crate::hardware::HardwareProfile;

/// A quantization preset. Ordered best-quality (largest) first in [`QUANTS`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quant {
    /// Canonical name as it appears in GGUF filenames, e.g. `Q4_K_M`.
    pub name: &'static str,
    /// Effective bits per weight, for sizing the weights.
    pub bits_per_weight: f64,
}

/// The quant ladder we consider, highest quality (largest) first. `Q4_K_M` is
/// the consumer sweet spot and the baseline the curated catalog ships at.
pub const QUANTS: &[Quant] = &[
    Quant {
        name: "Q8_0",
        bits_per_weight: 8.5,
    },
    Quant {
        name: "Q6_K",
        bits_per_weight: 6.6,
    },
    Quant {
        name: "Q5_K_M",
        bits_per_weight: 5.7,
    },
    Quant {
        name: "Q4_K_M",
        bits_per_weight: 4.9,
    },
    Quant {
        name: "Q3_K_M",
        bits_per_weight: 3.9,
    },
    Quant {
        name: "IQ3_XS",
        bits_per_weight: 3.3,
    },
];

/// The default context window we plan to serve a local model with. The KV cache
/// scales with this, so we budget against it rather than the model's (often far
/// larger) native maximum.
pub const PLANNED_CONTEXT: u32 = 8192;

/// How well a model is expected to run on the given hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Comfortable — fits with headroom to spare.
    Good,
    /// Will load but leaves little room; may be slow or pressure memory.
    Tight,
    /// Won't fit in the usable budget.
    TooBig,
}

/// A candidate download for a model at a particular quant.
#[derive(Debug, Clone)]
pub struct QuantCandidate {
    pub quant: String,
    /// On-disk weight size in bytes (exact from the source, or estimated).
    pub weight_bytes: u64,
}

/// Bytes of KV cache per context token when a model's own cost isn't known —
/// 128 KiB, a conservative cover for a GQA model's fp16 key/value cache.
pub const DEFAULT_KV_BYTES_PER_TOKEN: u64 = 128 * 1024;
/// Fixed overhead (bytes) for compute buffers and the runtime itself, on top of
/// weights and KV cache — ~1.2 GB.
const RUNTIME_OVERHEAD_BYTES: u64 = 1_200_000_000;

/// KV-cache + runtime overhead (bytes) for serving `context` tokens.
pub fn kv_overhead(context: u32) -> u64 {
    kv_overhead_at(context, DEFAULT_KV_BYTES_PER_TOKEN)
}

fn kv_overhead_at(context: u32, kv_bytes_per_token: u64) -> u64 {
    (context as u64)
        .saturating_mul(kv_bytes_per_token)
        .saturating_add(RUNTIME_OVERHEAD_BYTES)
}

/// Total memory (bytes) to run `weight_bytes` of weights at `context` tokens.
pub fn footprint(weight_bytes: u64, context: u32) -> u64 {
    weight_bytes.saturating_add(kv_overhead(context))
}

/// Verdict for a given weight size against a memory `budget`.
pub fn fit_for(weight_bytes: u64, context: u32, budget: u64) -> Fit {
    fit_at(weight_bytes, context, budget, DEFAULT_KV_BYTES_PER_TOKEN)
}

fn fit_at(weight_bytes: u64, context: u32, budget: u64, kv_bytes_per_token: u64) -> Fit {
    let need = weight_bytes.saturating_add(kv_overhead_at(context, kv_bytes_per_token));
    if need <= budget / 10 * 7 {
        Fit::Good
    } else if need <= budget {
        Fit::Tight
    } else {
        Fit::TooBig
    }
}

/// Convenience: fit a candidate against a hardware profile at the planned context.
pub fn fit_on(profile: &HardwareProfile, weight_bytes: u64) -> Fit {
    fit_for(weight_bytes, PLANNED_CONTEXT, profile.usable_budget)
}

/// Estimate a model's weight size at `bpw` bits/weight given its known size at a
/// reference quant. Used to fill in a quant ladder for the curated catalog,
/// where only the `Q4_K_M` size is published.
pub fn scale_weight_bytes(reference_bytes: u64, reference_bpw: f64, target_bpw: f64) -> u64 {
    if reference_bpw <= 0.0 {
        return reference_bytes;
    }
    (reference_bytes as f64 * (target_bpw / reference_bpw)) as u64
}

/// A conservative window cap for a model whose native context we couldn't read.
/// We'd rather serve less than over-commit KV cache against an unknown limit.
pub const UNKNOWN_NATIVE_CAP: u32 = 32_768;

/// Choose the largest context window to serve a model with that still fits the
/// memory `budget` (weights + KV cache), capped by the model's `native` window.
/// Floors at 2048 so we always serve *something*.
///
/// The window climbs as high as the model *and* the machine's memory allow:
/// the KV cache (see [`kv_overhead`]) is the real limiter, so a small model on a
/// large-memory machine can serve far more than the old flat 32K. When `native`
/// is unknown (0) we fall back to [`UNKNOWN_NATIVE_CAP`].
pub fn plan_context(budget: u64, weight_bytes: u64, native: u32) -> u32 {
    plan_context_at(budget, weight_bytes, native, DEFAULT_KV_BYTES_PER_TOKEN)
}

fn plan_context_at(budget: u64, weight_bytes: u64, native: u32, kv_bytes_per_token: u64) -> u32 {
    const LADDER: &[u32] = &[
        1_048_576, 524_288, 262_144, 131_072, 65_536, 32_768, 16_384, 8_192, 4_096, 2_048,
    ];
    let cap = if native == 0 {
        UNKNOWN_NATIVE_CAP
    } else {
        native
    };
    // The largest window that still leaves the machine comfortable: a `Good`
    // fit, at most 70% of the budget. This used to accept anything under the
    // budget line, which planned a 30B model on a 36 GB laptop at 64K — a
    // footprint that left every other app fighting for scraps and swapped the
    // moment the model was touched.
    for &c in LADDER {
        if c <= cap && fit_at(weight_bytes, c, budget, kv_bytes_per_token) == Fit::Good {
            return c;
        }
    }
    // Nothing is comfortable: the weights alone pass 70%. It is still the
    // user's chosen model, so run it at the window the model list rated it
    // `Tight` at (PLANNED_CONTEXT) or below — never more, since headroom is
    // already gone.
    for &c in LADDER {
        if c <= cap.min(PLANNED_CONTEXT)
            && fit_at(weight_bytes, c, budget, kv_bytes_per_token) == Fit::Tight
        {
            return c;
        }
    }
    2048
}

/// How one model will be served on this machine: the context window its
/// server starts with, and the memory that takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadPlan {
    pub context: u32,
    /// Weights + KV cache at `context` + runtime overhead.
    pub footprint_bytes: u64,
}

/// Plan a model's served context against the memory `budget`, as
/// [`plan_context`] does. `kv_bytes_per_token` is the model's measured KV
/// cost when the catalog knows it: a model with a compact cache (sliding-
/// window attention, few KV heads) fits a far larger window than the
/// [`DEFAULT_KV_BYTES_PER_TOKEN`] cover allows.
pub fn plan_load(
    budget: u64,
    weight_bytes: u64,
    native: u32,
    kv_bytes_per_token: Option<u64>,
) -> LoadPlan {
    let kv = kv_bytes_per_token.unwrap_or(DEFAULT_KV_BYTES_PER_TOKEN);
    let context = plan_context_at(budget, weight_bytes, native, kv);
    LoadPlan {
        context,
        footprint_bytes: weight_bytes.saturating_add(kv_overhead_at(context, kv)),
    }
}

/// Choose the best-quality quant that fits the `budget` at `context`. Candidates
/// must be ordered best-first (largest). Returns the first that is at least
/// `Tight`; if none fit, returns the smallest so we still suggest *something*
/// (the UI flags it as too big).
pub fn pick_quant(
    candidates: &[QuantCandidate],
    context: u32,
    budget: u64,
) -> Option<&QuantCandidate> {
    candidates
        .iter()
        .find(|c| fit_for(c.weight_bytes, context, budget) != Fit::TooBig)
        .or_else(|| candidates.last())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn fit_buckets_by_budget() {
        // ~2.27 GB of KV + overhead is added on top of weights at 8k context.
        let budget = 12 * GIB;
        // 5 GB weights → ~7.3 GB → under 70% of 12 GB → Good.
        assert_eq!(fit_for(5 * GIB, PLANNED_CONTEXT, budget), Fit::Good);
        // 9 GB weights → ~11.3 GB → between 70% and 100% → Tight.
        assert_eq!(fit_for(9 * GIB, PLANNED_CONTEXT, budget), Fit::Tight);
        // 20 GB weights → well over budget → TooBig.
        assert_eq!(fit_for(20 * GIB, PLANNED_CONTEXT, budget), Fit::TooBig);
    }

    #[test]
    fn a_compact_kv_cache_earns_a_larger_window() {
        // Inkling 2 Mini's 17.6 GB build on a 36 GB Mac (27 GiB budget): the
        // default KV cover leaves room for 8K, less than the harness's own
        // prompt. At its measured cost it serves 32K within the same budget.
        let (budget, weights) = (27 * GIB, 17_627_940_768);
        let default = plan_load(budget, weights, 1_048_576, None);
        assert_eq!(default.context, 8_192);
        assert_eq!(default.context, plan_context(budget, weights, 1_048_576));
        assert_eq!(default.footprint_bytes, footprint(weights, 8_192));

        let compact = plan_load(budget, weights, 1_048_576, Some(40 * 1024));
        assert_eq!(compact.context, 32_768);
        assert!(compact.footprint_bytes <= budget / 10 * 7);
        assert!(compact.footprint_bytes < footprint(weights, 32_768));
    }

    #[test]
    fn pick_quant_takes_best_that_fits() {
        // Best-first ladder of the same model at decreasing quants.
        let candidates = vec![
            QuantCandidate {
                quant: "Q8_0".into(),
                weight_bytes: 20 * GIB,
            },
            QuantCandidate {
                quant: "Q5_K_M".into(),
                weight_bytes: 12 * GIB,
            },
            QuantCandidate {
                quant: "Q4_K_M".into(),
                weight_bytes: 9 * GIB,
            },
            QuantCandidate {
                quant: "Q3_K_M".into(),
                weight_bytes: 6 * GIB,
            },
        ];
        // 16 GB budget → Q8 too big; Q5_K_M (~15 GB footprint) fits tight and is
        // the highest-quality that fits, so it wins over the smaller Q4_K_M.
        let pick = pick_quant(&candidates, PLANNED_CONTEXT, 16 * GIB).unwrap();
        assert_eq!(pick.quant, "Q5_K_M");
    }

    #[test]
    fn pick_quant_falls_back_to_smallest_when_nothing_fits() {
        let candidates = vec![
            QuantCandidate {
                quant: "Q8_0".into(),
                weight_bytes: 40 * GIB,
            },
            QuantCandidate {
                quant: "Q3_K_M".into(),
                weight_bytes: 24 * GIB,
            },
        ];
        let pick = pick_quant(&candidates, PLANNED_CONTEXT, 8 * GIB).unwrap();
        assert_eq!(pick.quant, "Q3_K_M");
    }

    #[test]
    fn plan_context_climbs_with_memory_up_to_native() {
        // A small 9B-ish model (~6 GB weights) with a 1M native window on a
        // big-memory machine should climb well past the old 32K lid.
        let weights = 6 * GIB;
        // ~96 GB usable: KV at 131072 tokens ≈ 17.2 GB + 1.2 GB + 6 GB ≈ 24 GB,
        // and 262144 ≈ 41 GB — both fit, so it should reach at least 131072.
        let ctx = plan_context(96 * GIB, weights, 1_048_576);
        assert!(ctx >= 131_072, "expected a large window, got {ctx}");
    }

    #[test]
    fn plan_context_stays_comfortable_not_merely_under_budget() {
        // The case that motivated the 70% line: a 16.7 GB Q4 30B on a 36 GB
        // machine (27 GB usable). Under budget alone allowed 64K (~26 GB);
        // comfortable caps it at 16K (~19 GB).
        let weights = 16_756_683_904;
        let budget = 27 * GIB;
        let ctx = plan_context(budget, weights, 131_072);
        assert_eq!(ctx, 16_384);
        assert_eq!(fit_for(weights, ctx, budget), Fit::Good);
        assert_eq!(fit_for(weights, 32_768, budget), Fit::Tight);
    }

    #[test]
    fn plan_context_runs_a_tight_model_at_the_rated_window_or_below() {
        // Weights alone pass 70% of the budget, so no window is `Good`. The
        // model still gets planned, at the PLANNED_CONTEXT it was rated at.
        let weights = 20 * GIB;
        let budget = 24 * GIB;
        assert_eq!(fit_for(weights, PLANNED_CONTEXT, budget), Fit::Tight);
        assert_eq!(plan_context(budget, weights, 131_072), PLANNED_CONTEXT);
        // With less room, it steps down rather than up.
        let ctx = plan_context(22 * GIB, weights, 131_072);
        assert!(ctx < PLANNED_CONTEXT, "got {ctx}");
        assert_eq!(fit_for(weights, ctx, 22 * GIB), Fit::Tight);
    }

    #[test]
    fn plan_context_never_exceeds_native_window() {
        // Plenty of memory, but the model only supports 8K natively.
        let ctx = plan_context(256 * GIB, 2 * GIB, 8_192);
        assert_eq!(ctx, 8_192);
        // A non-ladder native value clamps down to the largest ladder rung that
        // fits under it.
        let ctx = plan_context(256 * GIB, 2 * GIB, 40_000);
        assert_eq!(ctx, 32_768);
    }

    #[test]
    fn plan_context_caps_unknown_native_conservatively() {
        // Unknown native (0) + huge memory must not over-commit: cap at 32K.
        let ctx = plan_context(256 * GIB, 2 * GIB, 0);
        assert_eq!(ctx, UNKNOWN_NATIVE_CAP);
    }

    #[test]
    fn plan_context_shrinks_when_memory_is_tight() {
        // A 1M-native model on a small machine is limited by KV memory, not the
        // native window: an 8 GB budget can't hold a large window.
        let ctx = plan_context(8 * GIB, 4 * GIB, 1_048_576);
        assert!(
            ctx <= 32_768,
            "tight memory should keep the window small, got {ctx}"
        );
    }

    #[test]
    fn scaling_tracks_bits_per_weight() {
        // Q4_K_M (4.9 bpw) ~5 GB → Q8_0 (8.5 bpw) should be ~1.73x.
        let q4 = 5 * GIB;
        let q8 = scale_weight_bytes(q4, 4.9, 8.5);
        assert!(q8 > q4);
        let ratio = q8 as f64 / q4 as f64;
        assert!((ratio - 8.5 / 4.9).abs() < 0.01);
    }
}
