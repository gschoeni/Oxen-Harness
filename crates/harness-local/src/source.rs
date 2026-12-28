//! Where local models come from, unified across the curated catalog, Hugging
//! Face (paste or search), and Oxen.ai-hosted weights.
//!
//! Everything resolves to a [`ModelRef`] — one GGUF, at one quant, with enough
//! metadata to download it, run it under an alias, and show it nicely. The store
//! persists a `ModelRef` sidecar next to each download so arbitrary models keep
//! their identity across restarts.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::LocalError;

/// Canonical GGUF quantization tokens understood by the sizing and display code.
const KNOWN_QUANTS: &[&str] = &[
    "IQ2_XXS", "IQ3_XXS", "Q2_K_XL", "Q3_K_XL", "Q4_K_XL", "Q2_G64", "PQ2_0", "IQ4_XS", "IQ4_NL",
    "IQ2_XS", "IQ3_XS", "IQ3_M", "IQ3_S", "IQ2_M", "Q3_K_L", "Q3_K_M", "Q3_K_S", "Q4_K_M",
    "Q4_K_S", "Q4_K", "Q5_K_M", "Q5_K_S", "Q1_0", "Q2_0", "Q2_K", "Q6_K", "Q4_0", "Q4_1", "Q5_0",
    "Q5_1", "Q8_0", "BF16", "F16", "F32", "MXFP4",
];

/// Published filename spellings that normalize to a canonical quant name.
const QUANT_ALIASES: &[(&str, &str)] = &[("Q2_0_G64", "Q2_G64")];

/// Best-effort: extract the quant token from a GGUF filename (e.g.
/// `Qwen3-8B-Q4_K_M.gguf` → `Q4_K_M`). Returns the longest known token present.
pub fn parse_quant(file: &str) -> Option<String> {
    let upper = file.to_ascii_uppercase();

    if let Some((_, canonical)) = QUANT_ALIASES
        .iter()
        .filter(|(pattern, _)| upper.contains(pattern))
        .max_by_key(|(pattern, _)| pattern.len())
    {
        return Some((*canonical).to_string());
    }

    KNOWN_QUANTS
        .iter()
        .filter(|q| upper.contains(*q))
        .max_by_key(|q| q.len())
        .map(|q| q.to_string())
}

/// Best-effort parameter-size label from a repo/file name (e.g. `…-8B-…` →
/// `8B`, `…-30B-A3B-…` → `30B-A3B`).
pub fn parse_params(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    // Scan for a `<num>B` token, optionally followed by an MoE `-A<num>B` suffix.
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'B' {
                let mut end = i + 1;
                // Capture a MoE active-params suffix like `-A3B`.
                if upper[end..].starts_with("-A") {
                    let mut j = end + 2;
                    while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'B' {
                        end = j + 1;
                    }
                }
                return upper[start..end].to_string();
            }
        }
        i += 1;
    }
    String::new()
}

/// Approximate billions of parameters from a label like `8B` or `30B-A3B`, for
/// footprint estimates. Uses the leading (total) figure.
pub fn params_billions(label: &str) -> Option<f64> {
    let upper = label.to_ascii_uppercase();
    let digits: String = upper
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    digits.parse().ok()
}

/// Where a model's weights are hosted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Origin {
    /// A Hugging Face repo + GGUF file at a revision.
    HuggingFace {
        repo: String,
        file: String,
        revision: String,
    },
    /// An Oxen.ai repo + file at a revision (hub HTTP download).
    Oxen {
        repo: String,
        file: String,
        revision: String,
    },
}

/// One downloadable model: a single GGUF at a single quant, plus the metadata the
/// UI and runtime need. `id` doubles as the served alias and on-disk basename.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRef {
    pub id: String,
    pub display: String,
    /// Parameter-size label (e.g. `8B`); empty if unknown.
    pub params: String,
    /// Quant token (e.g. `Q4_K_M`); empty if unknown.
    pub quant: String,
    /// Native context window in tokens; 0 if unknown (the server caps it anyway).
    pub context: u32,
    /// Download size in bytes, every shard included (0 if unknown).
    pub size_bytes: u64,
    pub origin: Origin,
    /// Further files of a split GGUF, as paths in the same repo and revision
    /// as `origin`'s file (which is the first). They download beside the
    /// weights and are handed to `llama-server --shard`; see
    /// [`crate::store::ModelStore::shard_path`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shards: Vec<String>,
    /// Bytes of the download that `llama-server` reads from disk on demand
    /// instead of holding in memory, such as Qwen4's n-gram table, which
    /// `--lazy-mode auto` streams. Memory fit leaves them out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub streamed_bytes: u64,
    /// A speculative-decoding drafter that ships beside the weights, as a path
    /// in the same repo and revision. It downloads next to them and is handed
    /// to `llama-server --spec-draft-model`; llama.cpp reads the draft type
    /// from its metadata. Empty when the model ships none. Its bytes count in
    /// [`Self::size_bytes`], since it is part of the download and is loaded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub drafter: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl ModelRef {
    /// The direct HTTP URL to download the weights.
    pub fn download_url(&self) -> String {
        let (Origin::HuggingFace { file, .. } | Origin::Oxen { file, .. }) = &self.origin;
        self.url_for(file)
    }

    /// The bytes that load into memory: the download minus what is streamed.
    pub fn resident_bytes(&self) -> u64 {
        self.size_bytes.saturating_sub(self.streamed_bytes)
    }

    /// The direct HTTP URLs of the extra shards, in [`Self::shards`] order.
    pub fn shard_urls(&self) -> Vec<String> {
        self.shards.iter().map(|file| self.url_for(file)).collect()
    }

    /// The direct HTTP URL of the speculative drafter, when the model ships one.
    pub fn drafter_url(&self) -> Option<String> {
        (!self.drafter.is_empty()).then(|| self.url_for(&self.drafter))
    }

    /// The URL of `file` in this model's repo at its revision.
    fn url_for(&self, file: &str) -> String {
        match &self.origin {
            Origin::HuggingFace { repo, revision, .. } => {
                format!("https://huggingface.co/{repo}/resolve/{revision}/{file}?download=true")
            }
            // Oxen Hub serves files over HTTP at this path. Stub: adjust if the
            // hosted-weights repos land under a different route.
            Origin::Oxen { repo, revision, .. } => {
                format!("https://hub.oxen.ai/api/repos/{repo}/file/{revision}/{file}")
            }
        }
    }

    /// The auth header value (bearer token), if the origin needs one. HF uses the
    /// caller-supplied token; Oxen uses the caller-supplied Oxen key.
    pub fn needs_auth(&self) -> bool {
        matches!(self.origin, Origin::Oxen { .. })
    }
}

/// Build a stable slug for a model from its source coordinates, safe as a
/// filename and as a served alias.
pub fn slug(repo: &str, quant: &str) -> String {
    let base = repo.rsplit('/').next().unwrap_or(repo);
    let raw = if quant.is_empty() {
        base.to_string()
    } else {
        format!("{base}-{quant}")
    };
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

// ===========================================================================
// Hugging Face — paste a repo, list its GGUF quants, or search the hub.
// ===========================================================================

/// A search hit from the Hugging Face hub.
#[derive(Debug, Clone, Serialize)]
pub struct HfHit {
    /// The repo id, e.g. `bartowski/Qwen_Qwen3-8B-GGUF`.
    pub repo: String,
    pub downloads: u64,
    pub likes: u64,
    /// Parsed parameter-size label, best-effort.
    pub params: String,
}

#[derive(Deserialize)]
struct HfTreeEntry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct HfSearchEntry {
    id: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    likes: u64,
}

fn hf_request(client: &reqwest::Client, url: &str, token: Option<&str>) -> reqwest::RequestBuilder {
    let mut req = client.get(url);
    if let Some(t) = token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(t.trim());
    }
    req
}

/// Parse a pasted Hugging Face reference into `(repo, optional file, revision)`.
/// Accepts `owner/name`, a full `huggingface.co/...` URL, or a direct
/// `.../resolve/<rev>/<file>.gguf` / `.../blob/<rev>/<file>.gguf` link.
pub fn parse_hf_input(input: &str) -> Option<(String, Option<String>, String)> {
    let s = input.trim().trim_end_matches('/');
    let s = s
        .strip_prefix("https://huggingface.co/")
        .or_else(|| s.strip_prefix("http://huggingface.co/"))
        .or_else(|| s.strip_prefix("huggingface.co/"))
        .unwrap_or(s);
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let repo = format!("{}/{}", parts[0], parts[1]);
    // A resolve/blob link: owner/name/(resolve|blob)/<rev>/<path...>
    if parts.len() >= 5 && (parts[2] == "resolve" || parts[2] == "blob") {
        let revision = parts[3].to_string();
        let file = parts[4..].join("/");
        return Some((repo, Some(file), revision));
    }
    // owner/name/<file>.gguf
    if parts.len() >= 3 && parts[parts.len() - 1].ends_with(".gguf") {
        let file = parts[2..].join("/");
        return Some((repo, Some(file), "main".to_string()));
    }
    Some((repo, None, "main".to_string()))
}

/// List the GGUF files in a Hugging Face repo as installable [`ModelRef`]s, one
/// per quant, sorted largest-first (best quality first). `token` enables gated
/// or private repos.
pub async fn hf_list_quants(
    repo: &str,
    revision: &str,
    token: Option<&str>,
) -> Result<Vec<ModelRef>, LocalError> {
    let client = harness_http::client();
    let url = format!("https://huggingface.co/api/models/{repo}/tree/{revision}?recursive=true");
    let resp = harness_http::send_with_retry(
        hf_request(&client, &url, token),
        &harness_http::Backoff::brief(),
        true,
    )
    .await
    .map_err(|e| LocalError::Download(format!("Hugging Face request failed: {e}")))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(LocalError::Download(format!(
            "no access to {repo} — it may be gated or private; add a Hugging Face token"
        )));
    }
    if !resp.status().is_success() {
        return Err(LocalError::Download(format!(
            "Hugging Face returned HTTP {} for {repo}",
            resp.status().as_u16()
        )));
    }
    let entries: Vec<HfTreeEntry> = resp
        .json()
        .await
        .map_err(|e| LocalError::Download(format!("could not read Hugging Face response: {e}")))?;

    let params = parse_params(repo);
    let base = repo.rsplit('/').next().unwrap_or(repo);
    let mapped = entries
        .into_iter()
        .filter(|e| e.kind == "file" && e.path.to_ascii_lowercase().ends_with(".gguf"))
        // Skip multi-part shards for v1 (e.g. `-00001-of-00002`); single-file only.
        .filter(|e| !e.path.contains("-of-"))
        // Skip auxiliary GGUFs that aren't standalone models (e.g. `mmproj-*`
        // multimodal projectors, which only work paired with a base model).
        .filter(|e| !is_auxiliary_gguf(&e.path))
        .map(|e| {
            let quant = parse_quant(&e.path).unwrap_or_default();
            ModelRef {
                // A filename-based id so two files in one repo (e.g. a standard
                // and an `MTP` build of the same quant) never collide on disk.
                id: id_from_file(&e.path),
                display: format!(
                    "{base}{}",
                    if quant.is_empty() {
                        String::new()
                    } else {
                        format!(" · {quant}")
                    }
                ),
                params: params.clone(),
                quant,
                context: 0,
                size_bytes: e.size,
                origin: Origin::HuggingFace {
                    repo: repo.to_string(),
                    file: e.path,
                    revision: revision.to_string(),
                },
                shards: Vec::new(),
                streamed_bytes: 0,
                drafter: String::new(),
            }
        });

    // Collapse to one entry per quant: repos often ship several builds of the
    // same quant (e.g. a standard and an `-MTP-` variant) which would otherwise
    // show as confusing duplicates. Keep the canonical one — the shortest
    // filename, i.e. the plain build without an extra variant tag.
    let mut by_quant: std::collections::HashMap<String, ModelRef> =
        std::collections::HashMap::new();
    for r in mapped {
        match by_quant.get(&r.quant) {
            Some(kept) if hf_file_len(kept) <= hf_file_len(&r) => {}
            _ => {
                by_quant.insert(r.quant.clone(), r);
            }
        }
    }
    let mut refs: Vec<ModelRef> = by_quant.into_values().collect();
    refs.sort_by_key(|r| std::cmp::Reverse(r.size_bytes));
    if refs.is_empty() {
        return Err(LocalError::Download(format!(
            "no GGUF files found in {repo}"
        )));
    }
    Ok(refs)
}

/// Whether a GGUF is an auxiliary file rather than a standalone model — e.g. a
/// multimodal projector or speculative-decoding drafter, both of which only
/// work paired with a base model and should not be offered on their own.
pub(crate) fn is_auxiliary_gguf(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.starts_with("mmproj")
        || name.contains("-mmproj")
        || name.contains("-dspark-")
        || name.starts_with("dflash")
        || name.contains("-dflash-")
        || name.starts_with("mtp-")
}

/// The GGUF filename length for an HF ref (for picking the canonical/shortest
/// build per quant). Non-HF origins sort last.
fn hf_file_len(m: &ModelRef) -> usize {
    match &m.origin {
        Origin::HuggingFace { file, .. } => file.len(),
        _ => usize::MAX,
    }
}

/// A filename-safe, unique model id from a GGUF filename (its stem). This keeps
/// distinct files in one repo (a standard vs. an `MTP` build of the same quant)
/// from colliding on disk or on the served alias.
pub fn id_from_file(file: &str) -> String {
    let base = file.rsplit('/').next().unwrap_or(file);
    let stem = if base.to_ascii_lowercase().ends_with(".gguf") {
        &base[..base.len() - 5]
    } else {
        base
    };
    stem.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// Search the Hugging Face hub for GGUF repos matching `query`.
pub async fn hf_search(query: &str, token: Option<&str>) -> Result<Vec<HfHit>, LocalError> {
    let client = harness_http::client();
    let q = urlencode(query);
    let url = format!(
        "https://huggingface.co/api/models?search={q}&filter=gguf&sort=downloads&direction=-1&limit=25"
    );
    let resp = harness_http::send_with_retry(
        hf_request(&client, &url, token),
        &harness_http::Backoff::brief(),
        true,
    )
    .await
    .map_err(|e| LocalError::Download(format!("Hugging Face search failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(LocalError::Download(format!(
            "Hugging Face search returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let entries: Vec<HfSearchEntry> = resp
        .json()
        .await
        .map_err(|e| LocalError::Download(format!("could not read search response: {e}")))?;
    Ok(entries
        .into_iter()
        .map(|e| HfHit {
            params: parse_params(&e.id),
            repo: e.id,
            downloads: e.downloads,
            likes: e.likes,
        })
        .collect())
}

// ===========================================================================
// Oxen.ai cloud models — the hosted inference catalog served at
// `hub.oxen.ai/api/ai/models`, for autocompleting the Cloud Models settings.
// (These are hosted API models, not downloadable GGUF weights.)
// ===========================================================================

/// A cloud model offered by the Oxen.ai inference API.
#[derive(Debug, Clone, Serialize)]
pub struct OxenModelHit {
    /// The model id sent to the inference API, e.g. `claude-fable-5`.
    pub id: String,
    /// A friendly display name, e.g. `Claude Fable 5`.
    pub name: String,
    /// The organization/developer that made the model, best-effort.
    pub developer: String,
    /// A one-line summary, best-effort (may be empty).
    pub summary: String,
    /// The longer markdown description from the catalog (may be empty).
    pub description: String,
    /// The API route the model serves, e.g. `/chat/completions` (chat models)
    /// or `/images/generate` — lets callers filter to what they can run.
    pub endpoint: String,
    /// Per-token pricing when the model is token-billed (absent for image/
    /// time-billed models or when the catalog omits rates).
    pub pricing: Option<ModelPricing>,
    /// The model's input/output modalities, e.g. `["text"]` / `["text","image"]`.
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// The model's context window in tokens, when the catalog reports it.
    pub context_length: Option<u64>,
    /// The model's maximum reply size in tokens, when the catalog reports it.
    pub max_output_tokens: Option<u64>,
    /// The model's release date (`YYYY-MM-DD`), when the catalog reports it —
    /// what lets a picker lead with the newest models.
    pub released_at: Option<String>,
    /// The non-default service tiers the model can run on (e.g. `ultrafast`),
    /// each with its own per-token rates. Empty for most models.
    pub service_tiers: Vec<ServiceTierHit>,
    /// Whether the catalog says the model can drive tools (`None` when it
    /// doesn't say) — the harness needs that to run it as an agent.
    pub tools: Option<bool>,
    /// Whether the endpoint can serve the model right now (`None` when the
    /// catalog doesn't say).
    pub can_run_inference: Option<bool>,
}

/// A service tier a cloud model offers beyond the provider's default — sent
/// as the request's `service_tier`, billed at its own rates.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceTierHit {
    /// The tier id sent on the wire, e.g. `ultrafast`.
    pub id: String,
    /// The tier's per-token rates, when the catalog gives both or either.
    pub pricing: Option<ModelPricing>,
}

#[derive(Deserialize)]
struct OxenModelsResponse {
    #[serde(default)]
    data: Vec<OxenModelEntry>,
}

#[derive(Deserialize)]
struct OxenModelEntry {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    developer: Option<OxenDeveloper>,
    #[serde(default)]
    capabilities: Option<OxenCapabilities>,
    #[serde(default)]
    pricing: Option<OxenPricing>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    max_output_tokens: Option<u64>,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    can_run_inference: Option<bool>,
}

/// Per-token pricing for a token-billed model, as reported by the Oxen models
/// API. Costs are in US dollars *per token* (not per million).
#[derive(Debug, Clone, Deserialize)]
struct OxenPricing {
    #[serde(flatten)]
    rates: OxenTokenRates,
    /// The base rate's cache discount. Tiers carry none: the hub bills a
    /// tier's cache hits at that tier's input rate.
    #[serde(default)]
    cached_input_cost_per_token: Option<f64>,
    /// Rates for each non-default service tier the model offers, keyed by the
    /// tier id the request's `service_tier` names (e.g. `ultrafast`).
    #[serde(default)]
    token_cost_by_service_tier: BTreeMap<String, OxenTokenRates>,
}

impl OxenPricing {
    fn rates(&self) -> Option<ModelPricing> {
        self.rates.rates().map(|rates| ModelPricing {
            cached_input_cost_per_token: self.cached_input_cost_per_token,
            ..rates
        })
    }

    fn service_tiers(&self) -> Vec<ServiceTierHit> {
        self.token_cost_by_service_tier
            .iter()
            .map(|(id, rates)| ServiceTierHit {
                id: id.clone(),
                pricing: rates.rates(),
            })
            .collect()
    }
}

/// One set of per-token rates: the model's default, or one service tier's.
#[derive(Debug, Clone, Copy, Deserialize)]
struct OxenTokenRates {
    #[serde(default)]
    input_cost_per_token: Option<f64>,
    #[serde(default)]
    output_cost_per_token: Option<f64>,
}

impl OxenTokenRates {
    /// Usable per-token rates, when at least one is present; missing rates count
    /// as 0 so a model priced only on output still yields a real number.
    fn rates(self) -> Option<ModelPricing> {
        match (self.input_cost_per_token, self.output_cost_per_token) {
            (None, None) => None,
            (input, output) => Some(ModelPricing {
                input_cost_per_token: input.unwrap_or(0.0),
                output_cost_per_token: output.unwrap_or(0.0),
                cached_input_cost_per_token: None,
            }),
        }
    }
}

#[derive(Deserialize)]
struct OxenDeveloper {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct OxenCapabilities {
    #[serde(default)]
    input: Vec<String>,
    #[serde(default)]
    output: Vec<String>,
    /// Whether the model can drive tools — what makes it usable as an agent.
    #[serde(default)]
    tools: Option<bool>,
}

/// GET `{base_url}/models` from an Oxen-compatible inference endpoint and parse
/// the catalog. `base_url` is the same base that serves model requests (e.g.
/// `https://hub.oxen.ai/api/ai`), so self-hosted endpoints list their own models.
async fn fetch_oxen_models(
    base_url: &str,
    token: Option<&str>,
) -> Result<Vec<OxenModelEntry>, LocalError> {
    let client = harness_http::client();
    let mut req = client.get(format!("{}/models", base_url.trim_end_matches('/')));
    if let Some(t) = token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(t.trim());
    }
    let resp = harness_http::send_with_retry(req, &harness_http::Backoff::brief(), true)
        .await
        .map_err(|e| LocalError::Download(format!("Oxen models request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(LocalError::Download(format!(
            "Oxen models API returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body: OxenModelsResponse = resp
        .json()
        .await
        .map_err(|e| LocalError::Download(format!("could not read Oxen models response: {e}")))?;
    // Every catalog fetch refreshes the per-model limits cache as a side
    // effect, so context windows and reply caps stay current wherever the
    // catalog is consulted (search, pricing warm-ups, usage reports) without
    // each caller having to remember to do it.
    crate::limits::record(body.data.iter().map(|e| {
        (
            e.id.clone(),
            crate::limits::ModelLimits {
                context_length: e.context_length,
                max_output_tokens: e.max_output_tokens,
                accepts_images: e
                    .capabilities
                    .as_ref()
                    .map(|c| c.input.iter().any(|i| i == "image")),
                service_tiers: e
                    .pricing
                    .as_ref()
                    .map(|p| p.token_cost_by_service_tier.keys().cloned().collect())
                    .unwrap_or_default(),
            },
        )
    }));
    let agents =
        crate::agent_models::select(body.data.iter().map(|e| crate::agent_models::CatalogRow {
            id: &e.id,
            name: e.display_name.as_deref().unwrap_or_default(),
            endpoint: e.endpoint.as_deref().unwrap_or_default(),
            tools: e.capabilities.as_ref().and_then(|c| c.tools),
            runnable: e.can_run_inference,
            released_at: e.released_at.as_deref(),
        }));
    crate::agent_models::record(base_url, agents);
    Ok(body.data)
}

/// Fetch `base_url`'s catalog for what the fetch leaves cached: the agent
/// models it offers, their limits and their rates.
pub async fn refresh_catalog(base_url: &str, token: Option<&str>) -> Result<(), LocalError> {
    oxen_model_pricing_catalog_at(base_url, token)
        .await
        .map(drop)
}

/// Fetch `base_url`'s model catalog and filter it to those matching `query`
/// (case-insensitive substring over id / name / developer). An empty query
/// returns the whole catalog. Results are sorted so text models come first
/// (the common chat case), then alphabetically by name.
pub async fn oxen_search_models(
    base_url: &str,
    query: &str,
    token: Option<&str>,
) -> Result<Vec<OxenModelHit>, LocalError> {
    let needle = query.trim().to_ascii_lowercase();
    let mut hits: Vec<OxenModelHit> = fetch_oxen_models(base_url, token)
        .await?
        .into_iter()
        .map(|e| {
            let name = e
                .display_name
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| e.id.clone());
            let developer = e.developer.and_then(|d| d.name).unwrap_or_default();
            let tools = e.capabilities.as_ref().and_then(|c| c.tools);
            let (inputs, outputs) = e
                .capabilities
                .map(|c| (c.input, c.output))
                .unwrap_or_default();
            OxenModelHit {
                id: e.id,
                name,
                developer,
                summary: e.summary.unwrap_or_default(),
                description: e.description.unwrap_or_default(),
                endpoint: e.endpoint.unwrap_or_default(),
                pricing: e.pricing.as_ref().and_then(OxenPricing::rates),
                service_tiers: e
                    .pricing
                    .as_ref()
                    .map(OxenPricing::service_tiers)
                    .unwrap_or_default(),
                inputs,
                outputs,
                context_length: e.context_length,
                max_output_tokens: e.max_output_tokens,
                released_at: e.released_at.filter(|d| !d.is_empty()),
                tools,
                can_run_inference: e.can_run_inference,
            }
        })
        .filter(|h| {
            needle.is_empty()
                || h.id.to_ascii_lowercase().contains(&needle)
                || h.name.to_ascii_lowercase().contains(&needle)
                || h.developer.to_ascii_lowercase().contains(&needle)
        })
        .collect();

    hits.sort_by(|a, b| {
        let a_text = a.outputs.iter().any(|o| o == "text");
        let b_text = b.outputs.iter().any(|o| o == "text");
        b_text.cmp(&a_text).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(hits)
}

/// What writing a prompt token into the provider's cache costs on top of the
/// input rate, as a fraction of it: Anthropic's five-minute cache writes bill
/// at 1.25× input, and the hub passes that through. (One-hour writes cost
/// 2×, but the harness never asks for that lifetime.)
pub const CACHE_WRITE_PREMIUM: f64 = 0.25;

/// Per-token US-dollar pricing for a cloud model (input and output priced
/// separately, matching the Oxen models API's `input_cost_per_token` /
/// `output_cost_per_token`). Costs are per single token.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input_cost_per_token: f64,
    pub output_cost_per_token: f64,
    /// What a prompt token served from the provider's cache bills at, when
    /// the catalog publishes a discount. Without one, cached tokens bill at
    /// the full input rate — the hub's rule, so the meter matches the bill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_cost_per_token: Option<f64>,
}

impl ModelPricing {
    /// The dollar cost of `input_tokens` prompt tokens plus `output_tokens`
    /// completion tokens at these rates, with no cache hits.
    pub fn cost_of(&self, input_tokens: usize, output_tokens: usize) -> f64 {
        self.cost_with_cache(input_tokens, 0, output_tokens)
    }

    /// [`Self::cost_of`] where `cached_tokens` of the prompt were cache hits.
    /// Clamped to the prompt, as the hub does, so an over-report can't make
    /// the uncached share negative.
    pub fn cost_with_cache(
        &self,
        input_tokens: usize,
        cached_tokens: usize,
        output_tokens: usize,
    ) -> f64 {
        self.cost_of_call(input_tokens, cached_tokens, 0, output_tokens)
    }

    /// [`Self::cost_with_cache`] where `cache_write_tokens` of the prompt were
    /// also written into the provider's cache. Written tokens are among the
    /// uncached ones and bill at the input rate like them, plus the
    /// [`CACHE_WRITE_PREMIUM`] — the hub's rule, clamped the same way so an
    /// over-report can't bill more writes than uncached tokens.
    pub fn cost_of_call(
        &self,
        input_tokens: usize,
        cached_tokens: usize,
        cache_write_tokens: usize,
        output_tokens: usize,
    ) -> f64 {
        let cached = cached_tokens.min(input_tokens);
        let written = cache_write_tokens.min(input_tokens - cached);
        let cached_rate = self
            .cached_input_cost_per_token
            .unwrap_or(self.input_cost_per_token);
        (input_tokens - cached) as f64 * self.input_cost_per_token
            + written as f64 * self.input_cost_per_token * CACHE_WRITE_PREMIUM
            + cached as f64 * cached_rate
            + output_tokens as f64 * self.output_cost_per_token
    }
}

/// Fetch the Oxen.ai cloud model catalog and return the per-token pricing for
/// `model_id`, if the API lists it with token-based pricing. Returns `None` for
/// unknown/local models or when the catalog omits pricing — callers should treat
/// that as "cost unavailable" rather than $0.
pub async fn oxen_model_pricing(
    model_id: &str,
    token: Option<&str>,
) -> Result<Option<ModelPricing>, LocalError> {
    Ok(oxen_model_pricing_catalog(token).await?.remove(model_id))
}

/// Fetch all token-priced Oxen cloud models in one catalog request. Usage
/// reports call this once and price every recorded model from the returned map,
/// avoiding one network round-trip per row.
pub async fn oxen_model_pricing_catalog(
    token: Option<&str>,
) -> Result<HashMap<String, ModelPricing>, LocalError> {
    oxen_model_pricing_catalog_at("https://hub.oxen.ai/api/ai", token).await
}

/// Fetch token pricing from an Oxen-compatible inference endpoint's model
/// catalog. Self-hosted endpoints can advertise their own rates, so callers
/// should use the same base URL that serves their model requests.
pub async fn oxen_model_pricing_catalog_at(
    base_url: &str,
    token: Option<&str>,
) -> Result<HashMap<String, ModelPricing>, LocalError> {
    // Each priced service tier gets its own entry under its billing key, so
    // usage recorded on a tier (see `rates::billing_key`) prices at its rate.
    let catalog: HashMap<String, ModelPricing> = fetch_oxen_models(base_url, token)
        .await?
        .into_iter()
        .flat_map(|entry| {
            let Some(pricing) = entry.pricing else {
                return Vec::new();
            };
            let mut rows: Vec<(String, ModelPricing)> = pricing
                .service_tiers()
                .into_iter()
                .filter_map(|tier| {
                    let key = crate::rates::billing_key(&entry.id, Some(&tier.id));
                    tier.pricing.map(|rates| (key, rates))
                })
                .collect();
            rows.extend(pricing.rates().map(|rates| (entry.id, rates)));
            rows
        })
        .collect();
    // Remember the rates on disk so the next startup can price all-time
    // spend before this fetch would have landed (see `rates`).
    crate::rates::record(catalog.iter().map(|(id, rate)| (id.clone(), *rate)));
    Ok(catalog)
}

/// Minimal percent-encoding for a query string (alnum + a few safe chars pass).
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pricing_catalog_uses_the_configured_endpoint() {
        // Every catalog fetch writes the limits cache: keep it out of the
        // real harness dir, and out of the other tests' way.
        let _home = crate::temp_harness_dir();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api/ai/models")
            .match_header("authorization", "Bearer endpoint-key")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"data":[{"id":"muse-spark-1-1","pricing":{
                    "input_cost_per_token":0.000001,"output_cost_per_token":0.000002
                }}]}"#,
            )
            .create_async()
            .await;

        let pricing = oxen_model_pricing_catalog_at(
            &format!("{}/api/ai", server.url()),
            Some("endpoint-key"),
        )
        .await
        .unwrap();

        assert_eq!(pricing["muse-spark-1-1"].cost_of(1_000, 500), 0.002);
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn service_tiers_are_listed_cached_and_priced_under_their_billing_key() {
        let _home = crate::temp_harness_dir();
        let mut server = mockito::Server::new_async().await;
        // The shape the Oxen models API serves for a model with an
        // `ultrafast` tier (gpt-6-1-sol, October 2026).
        server
            .mock("GET", "/api/ai/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"data":[{"id":"gpt-6-1-sol","endpoint":"/chat/completions",
                    "pricing":{"input_cost_per_token":0.0000026,"method":"token",
                      "cached_input_cost_per_token":null,"output_cost_per_token":0.000013,
                      "token_cost_by_service_tier":{"ultrafast":{
                        "input_cost_per_token":0.0000156,"output_cost_per_token":0.000078}}}},
                   {"id":"claude-sonnet-5-5","endpoint":"/chat/completions",
                    "pricing":{"input_cost_per_token":0.0000022,"output_cost_per_token":0.000011,
                      "cached_input_cost_per_token":0.00000022}}
                ]}"#,
            )
            .expect(2)
            .create_async()
            .await;
        let base = format!("{}/api/ai", server.url());

        let hits = oxen_search_models(&base, "", None).await.unwrap();
        let sol = hits.iter().find(|h| h.id == "gpt-6-1-sol").unwrap();
        assert_eq!(sol.service_tiers.len(), 1);
        assert_eq!(sol.service_tiers[0].id, "ultrafast");
        let fast = sol.service_tiers[0].pricing.unwrap();
        assert_eq!(fast.output_cost_per_token, 0.000078);
        // The default rates are still the model's own.
        assert_eq!(sol.pricing.unwrap().output_cost_per_token, 0.000013);
        let sonnet = hits.iter().find(|h| h.id == "claude-sonnet-5-5").unwrap();
        assert!(sonnet.service_tiers.is_empty());

        // The fetch cached which tiers each model offers.
        assert_eq!(
            crate::limits::service_tiers("gpt-6-1-sol"),
            vec!["ultrafast"]
        );
        assert!(crate::limits::service_tiers("claude-sonnet-5-5").is_empty());

        let pricing = oxen_model_pricing_catalog_at(&base, None).await.unwrap();
        let key = crate::rates::billing_key("gpt-6-1-sol", Some("ultrafast"));
        assert_eq!(key, "gpt-6-1-sol@ultrafast");
        assert_eq!(pricing[&key].output_cost_per_token, 0.000078);
        assert_eq!(pricing["gpt-6-1-sol"].output_cost_per_token, 0.000013);
        // A published cache discount rides on the base rate only; a tier's
        // cache hits bill at the tier's input rate, as the hub charges them.
        assert_eq!(pricing["gpt-6-1-sol"].cached_input_cost_per_token, None);
        assert_eq!(pricing[&key].cached_input_cost_per_token, None);
        assert_eq!(
            pricing["claude-sonnet-5-5"].cached_input_cost_per_token,
            Some(0.00000022)
        );
    }

    #[test]
    fn cache_writes_bill_the_premium_on_top_of_the_input_rate() {
        let rate = ModelPricing {
            input_cost_per_token: 0.000_002,
            output_cost_per_token: 0.000_01,
            cached_input_cost_per_token: Some(0.000_000_1),
        };
        // The hub's bill for a 27,310-token prompt that wrote 27,308 tokens
        // to the cache and answered in 19 (claude-sonnet-5-5 on the local
        // hub, Nov 30 2026): $0.068464.
        assert!((rate.cost_of_call(27_310, 0, 27_308, 19) - 0.068_464).abs() < 1e-9);
        // The next round read them back: $0.0028488.
        assert!((rate.cost_of_call(27_352, 27_308, 0, 3) - 0.002_848_8).abs() < 1e-9);
        // No writes is the plain cached price.
        assert_eq!(
            rate.cost_of_call(1_000, 900, 0, 10),
            rate.cost_with_cache(1_000, 900, 10)
        );
        // Writes are clamped to the uncached tokens, as the hub clamps them.
        assert_eq!(
            rate.cost_of_call(1_000, 900, 5_000, 0),
            rate.cost_of_call(1_000, 900, 100, 0)
        );
    }

    #[test]
    fn cache_hits_bill_at_the_cached_rate_or_else_the_input_rate() {
        let mut rate = ModelPricing {
            input_cost_per_token: 0.001,
            output_cost_per_token: 0.01,
            cached_input_cost_per_token: None,
        };
        // No published discount: a cache hit costs what any prompt token does.
        assert!((rate.cost_with_cache(1_000, 900, 10) - 1.1).abs() < 1e-9);
        assert_eq!(rate.cost_with_cache(1_000, 0, 10), rate.cost_of(1_000, 10));

        rate.cached_input_cost_per_token = Some(0.0001);
        // 100 uncached × 0.001 + 900 cached × 0.0001 + 10 out × 0.01.
        assert!((rate.cost_with_cache(1_000, 900, 10) - 0.29).abs() < 1e-9);
        // An over-reported hit count is clamped to the prompt.
        assert!((rate.cost_with_cache(1_000, 5_000, 0) - 0.1).abs() < 1e-9);
    }

    #[tokio::test]
    async fn model_search_uses_the_configured_endpoint_and_carries_details() {
        // Every catalog fetch writes the limits cache: keep it out of the
        // real harness dir, and out of the other tests' way.
        let _home = crate::temp_harness_dir();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/api/ai/models")
            .match_header("authorization", "Bearer endpoint-key")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"data":[
                    {"id":"muse-spark-1-1","display_name":"Muse Spark 1.1",
                     "summary":"Fast and cheap","description":"A **speedy** model.",
                     "endpoint":"/chat/completions",
                     "developer":{"name":"Muse"},
                     "capabilities":{"input":["text"],"output":["text"]},
                     "pricing":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002}},
                    {"id":"pix-gen","display_name":"Pix Gen",
                     "endpoint":"/images/generate",
                     "capabilities":{"input":["text"],"output":["image"]},
                     "pricing":{"cost_per_image":0.01,"method":"per_image"}}
                ]}"#,
            )
            .expect(2)
            .create_async()
            .await;

        let hits = oxen_search_models(
            &format!("{}/api/ai", server.url()),
            "",
            Some("endpoint-key"),
        )
        .await
        .unwrap();

        // Text-output models sort first; image models still list (no pricing).
        assert_eq!(hits.len(), 2);
        let muse = &hits[0];
        assert_eq!(muse.id, "muse-spark-1-1");
        assert_eq!(muse.developer, "Muse");
        assert_eq!(muse.summary, "Fast and cheap");
        assert_eq!(muse.description, "A **speedy** model.");
        assert_eq!(muse.endpoint, "/chat/completions");
        let rates = muse.pricing.unwrap();
        assert_eq!(rates.input_cost_per_token, 0.000001);
        assert_eq!(rates.output_cost_per_token, 0.000002);
        assert!(hits[1].pricing.is_none());

        // Query filters over id / name / developer.
        let hits = oxen_search_models(
            &format!("{}/api/ai", server.url()),
            "muse",
            Some("endpoint-key"),
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "muse-spark-1-1");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn catalog_fetch_caches_the_tool_capable_chat_models() {
        let _home = crate::temp_harness_dir();
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/api/ai/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"data":[
                    {"id":"agent-old","display_name":"Agent Old","endpoint":"/chat/completions",
                     "released_at":"2026-01-02","can_run_inference":true,
                     "capabilities":{"input":["text"],"output":["text"],"tools":true}},
                    {"id":"chatty","endpoint":"/chat/completions","released_at":"2026-12-01",
                     "capabilities":{"input":["text"],"output":["text"],"tools":false}},
                    {"id":"agent-new","display_name":"Agent New","endpoint":"/chat/completions",
                     "released_at":"2026-11-09","can_run_inference":true,
                     "capabilities":{"input":["text"],"output":["text"],"tools":true}}
                ]}"#,
            )
            .create_async()
            .await;

        let hits = oxen_search_models(&format!("{}/api/ai", server.url()), "", None)
            .await
            .unwrap();
        let chatty = hits.iter().find(|h| h.id == "chatty").unwrap();
        assert_eq!(chatty.tools, Some(false));

        let cached: Vec<String> = crate::agent_models::load(&format!("{}/api/ai", server.url()))
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(cached, ["agent-new", "agent-old"]);
    }

    #[tokio::test]
    async fn catalog_fetch_carries_and_caches_model_limits() {
        let _home = crate::temp_harness_dir();
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/api/ai/models")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"data":[
                    {"id":"muse-spark-1-1","endpoint":"/chat/completions",
                     "capabilities":{"input":["text"],"output":["text"]},
                     "context_length":1000000,"max_output_tokens":64000,
                     "released_at":"2026-09-02"},
                    {"id":"older-model","endpoint":"/chat/completions",
                     "context_length":null,"max_output_tokens":null}
                ]}"#,
            )
            .create_async()
            .await;

        let hits = oxen_search_models(&format!("{}/api/ai", server.url()), "", None)
            .await
            .unwrap();

        // The hits surface the reported limits (nulls stay None)…
        let muse = hits.iter().find(|h| h.id == "muse-spark-1-1").unwrap();
        assert_eq!(muse.context_length, Some(1_000_000));
        assert_eq!(muse.max_output_tokens, Some(64_000));
        // The release date rides along so pickers can lead with new models.
        assert_eq!(muse.released_at.as_deref(), Some("2026-09-02"));
        let older = hits.iter().find(|h| h.id == "older-model").unwrap();
        assert_eq!(older.context_length, None);

        // …and the fetch refreshed the on-disk cache as a side effect, with
        // the null-reporting model left out rather than stored as empty.
        assert_eq!(
            crate::limits::context_window("muse-spark-1-1"),
            Some(1_000_000)
        );
        assert_eq!(
            crate::limits::max_output_tokens("muse-spark-1-1"),
            Some(64_000)
        );
        assert_eq!(crate::limits::get("older-model"), None);
    }

    #[test]
    fn parses_quant_longest_match() {
        assert_eq!(
            parse_quant("Qwen3-8B-Q4_K_M.gguf").as_deref(),
            Some("Q4_K_M")
        );
        assert_eq!(parse_quant("model-Q8_0.gguf").as_deref(), Some("Q8_0"));
        assert_eq!(parse_quant("model-IQ4_XS.gguf").as_deref(), Some("IQ4_XS"));
        assert_eq!(parse_quant("model-PQ2_0.gguf").as_deref(), Some("PQ2_0"));
        assert_eq!(parse_quant("Bonsai-27B-Q1_0.gguf").as_deref(), Some("Q1_0"));
        assert_eq!(
            parse_quant("Ternary-Bonsai-27B-Q2_g64.gguf").as_deref(),
            Some("Q2_G64")
        );
        assert_eq!(
            parse_quant("Ternary-Bonsai-8B-Q2_0_g64.gguf").as_deref(),
            Some("Q2_G64"),
            "the alternate group-64 spelling must not collapse into Q2_0"
        );
        assert_eq!(parse_quant("model.gguf"), None);
    }

    #[test]
    fn every_fit_quant_is_parseable_from_a_filename() {
        // fit::QUANTS drives sizing; KNOWN_QUANTS drives parse_quant. If fit
        // knows a quant that KNOWN_QUANTS doesn't, a downloaded file at that
        // quant would parse as "unknown". Keep the two lists in lockstep.
        for q in crate::fit::QUANTS {
            assert!(
                parse_quant(&format!("model-{}.gguf", q.name)).as_deref() == Some(q.name),
                "fit::QUANTS has `{}`, not recoverable by parse_quant/KNOWN_QUANTS",
                q.name
            );
        }
    }

    #[test]
    fn parses_params_including_moe() {
        assert_eq!(parse_params("bartowski/Qwen_Qwen3-8B-GGUF"), "8B");
        assert_eq!(parse_params("Qwen3-30B-A3B-GGUF"), "30B-A3B");
        assert_eq!(parse_params("some-random-repo"), "");
        assert_eq!(params_billions("30B-A3B"), Some(30.0));
        assert_eq!(params_billions("0.6B"), Some(0.6));
    }

    #[test]
    fn slug_is_filename_safe() {
        assert_eq!(
            slug("bartowski/Qwen_Qwen3-8B-GGUF", "Q4_K_M"),
            "qwen_qwen3-8b-gguf-q4_k_m".replace('_', "-")
        );
    }

    #[test]
    fn parses_hf_inputs() {
        assert_eq!(
            parse_hf_input("bartowski/Qwen_Qwen3-8B-GGUF"),
            Some(("bartowski/Qwen_Qwen3-8B-GGUF".into(), None, "main".into()))
        );
        assert_eq!(
            parse_hf_input("https://huggingface.co/owner/name/resolve/main/file-Q4_K_M.gguf"),
            Some((
                "owner/name".into(),
                Some("file-Q4_K_M.gguf".into()),
                "main".into()
            ))
        );
        assert_eq!(
            parse_hf_input("https://huggingface.co/owner/name"),
            Some(("owner/name".into(), None, "main".into()))
        );
        assert_eq!(parse_hf_input("notarepo"), None);
    }

    #[test]
    fn auxiliary_gguf_is_detected() {
        assert!(is_auxiliary_gguf("mmproj-Qwythos-9B-F16.gguf"));
        assert!(is_auxiliary_gguf("mmproj-Qwythos-9B-f16.gguf"));
        assert!(is_auxiliary_gguf("some/path/mmproj-model.gguf"));
        assert!(is_auxiliary_gguf("Bonsai-27B-dspark-Q4_1.gguf"));
        assert!(is_auxiliary_gguf("dflash-Muse-Glimmer-30B-Q4_K_M.gguf"));
        assert!(is_auxiliary_gguf("some/path/dflash-kquant.gguf"));
        assert!(is_auxiliary_gguf("Muse-Glimmer-30B-dflash-Q4_K_M.gguf"));
        assert!(!is_auxiliary_gguf("Qwythos-9B-Q4_K_M.gguf"));
        // Multi-token-prediction drafters ship beside the base model.
        assert!(is_auxiliary_gguf("mtp-Qwen3.8-27B-Q4_0.gguf"));
        assert!(!is_auxiliary_gguf("Qwen3.8-27B-UD-Q4_K_M.gguf"));
        assert!(!is_auxiliary_gguf(
            "Muse-Glimmer-30B-KQuant-17GB-Q4_K_M.gguf"
        ));
    }

    #[test]
    fn id_from_file_is_unique_and_safe() {
        // The standard and MTP builds of the same quant get distinct ids.
        let a = id_from_file("Qwythos-9B-Claude-Mythos-5-1M-BF16.gguf");
        let b = id_from_file("Qwythos-9B-Claude-Mythos-5-1M-MTP-BF16.gguf");
        assert_ne!(a, b);
        assert_eq!(a, "qwythos-9b-claude-mythos-5-1m-bf16");
        assert!(b.contains("mtp"));
        // Strips a subdir + is lowercase/filename-safe.
        assert_eq!(id_from_file("sub/Model_Q8_0.gguf"), "model-q8-0");
    }

    #[test]
    fn download_urls() {
        let hf = ModelRef {
            id: "x".into(),
            display: "x".into(),
            params: "".into(),
            quant: "Q4_K_M".into(),
            context: 0,
            size_bytes: 0,
            origin: Origin::HuggingFace {
                repo: "o/n".into(),
                file: "q/f-00001-of-00002.gguf".into(),
                revision: "main".into(),
            },
            shards: vec!["q/f-00002-of-00002.gguf".into()],
            streamed_bytes: 0,
            drafter: String::new(),
        };
        assert_eq!(
            hf.download_url(),
            "https://huggingface.co/o/n/resolve/main/q/f-00001-of-00002.gguf?download=true"
        );
        assert_eq!(
            hf.shard_urls(),
            vec!["https://huggingface.co/o/n/resolve/main/q/f-00002-of-00002.gguf?download=true"]
        );
        assert!(!hf.needs_auth());
    }

    #[test]
    fn a_single_file_sidecar_still_reads_and_writes_without_shards() {
        let old = r#"{"id":"x","display":"x","params":"","quant":"","context":0,"size_bytes":0,
            "origin":{"kind":"huggingface","repo":"o/n","file":"f.gguf","revision":"main"}}"#;
        let m: ModelRef = serde_json::from_str(old).expect("pre-shard sidecars still parse");
        assert!(m.shards.is_empty());
        assert!(!serde_json::to_string(&m).unwrap().contains("shards"));
    }
}
