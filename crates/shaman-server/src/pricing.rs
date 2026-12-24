use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};

use crate::protocol::{
    CacheWritePrice, Cost, CostBasis, DividedUsage, LapsePenalty, ModelId, ModelShare, ProviderId,
    Usage,
};
use crate::runtime::protect_current_user_file;

const DEFAULT_SOURCE_ENDPOINT: &str = "https://models.dev/api.json";
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_FILE: &str = "models-dev-pricing.json";
const USD_PER_MILLION_TOKENS: f64 = 1_000_000.0;

/// The models.dev catalogs a Model maker prices its own Models in, makers before the resellers
/// some of them are listed by too: Alibaba resells GLM and Kimi, so Z.AI and Moonshot AI come
/// before it. A Model named without a catalog is priced in the first of them listing it.
const MAKER_CATALOGS: [&str; 12] = [
    "anthropic",
    "openai",
    "google",
    "xai",
    "mistral",
    "deepseek",
    "moonshotai",
    "zai",
    "minimax",
    "meta",
    "cohere",
    "alibaba",
];

/// One Model as models.dev identifies it. The Provider identifier belongs to
/// the pricing catalog rather than Shaman's Provider vocabulary: for example,
/// Codex Models use models.dev's `openai` catalog.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ModelsDevModel {
    provider: String,
    model: ModelId,
}

impl ModelsDevModel {
    pub fn new(provider: impl Into<String>, model: ModelId) -> Self {
        Self {
            provider: provider.into(),
            model,
        }
    }
}

/// A Cost computed from the rate table. Its Basis is fixed by construction so
/// a caller cannot accidentally record an estimate as Provider-reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EstimatedCost {
    cost: Cost,
}

impl EstimatedCost {
    pub const fn cost(self) -> Cost {
        self.cost
    }

    pub const fn basis(self) -> CostBasis {
        CostBasis::Estimated
    }
}

/// A Turn's reading priced from a rate table by the one rule every
/// Estimated Cost follows: each Model Share's part of the Usage at that
/// Share's Actual Model, and only the unattributed remainder — all of it, on
/// a reading holding no Shares — at the Agent Selection's Model. A reading
/// with no Shares is priced exactly as one estimate at the Selection's Model.
///
/// It builds the Shares itself from the parts a Provider attributes, so it
/// can never restate a Share some other source priced. It stops short of a
/// [`MeteredCost`](crate::provider::MeteredCost) because the Cost Coverage
/// an estimate is stated on is the Provider's to say, not the rate table's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareEstimate {
    cost: Option<EstimatedCost>,
    is_partial: bool,
    model_shares: Vec<ModelShare>,
}

impl ShareEstimate {
    /// Prices `usage`, which `shares` — each a Model and the Usage the
    /// Provider attributes to it — divide as [`DividedUsage`] does, with
    /// `price`, which answers what some Usage costs at one Model, absent
    /// where it has no price for it.
    fn priced(
        usage: &Usage,
        selection: &ModelId,
        shares: &[(ModelId, Usage)],
        mut price: impl FnMut(&ModelId, &Usage) -> Option<Cost>,
    ) -> Self {
        let divided = DividedUsage::of(usage, shares.iter().map(|(model, usage)| (model, usage)));
        // Each Share's, in order, then the remainder's where it is priced.
        let priced: Vec<Option<Cost>> = divided
            .by_model(selection)
            .map(|(model, part)| price(model, part))
            .collect();
        let model_shares = divided
            .shares()
            .iter()
            .zip(&priced)
            .map(|((model, part), &cost)| ModelShare {
                model: (*model).clone(),
                usage: part.clone(),
                cost,
                // A rate table prices a part whole or not at all.
                cost_is_partial: false,
            })
            .collect();
        let mut cost = None::<Cost>;
        let mut is_partial = false;
        for part in priced {
            match part.and_then(|part| cost.map_or(Some(part), |cost| cost.checked_add(part))) {
                Some(sum) => cost = Some(sum),
                None => is_partial = true,
            }
        }
        Self {
            cost: cost.map(|cost| EstimatedCost { cost }),
            is_partial,
            model_shares,
        }
    }

    /// What the reading cost: its Shares' and its remainder's estimates
    /// added up, absent where nothing priced any part of it.
    pub const fn cost(&self) -> Option<EstimatedCost> {
        self.cost
    }

    /// Whether some part of the reading — a Share, or the remainder — has
    /// no price, so [`Self::cost`] says less than it cost.
    pub const fn is_partial(&self) -> bool {
        self.is_partial
    }

    /// The Shares, each stating the part of the reading it was priced at and
    /// its Estimated Cost at its Actual Model, or none where that Model has
    /// no price for its part.
    pub fn into_model_shares(self) -> Vec<ModelShare> {
        self.model_shares
    }
}

/// What a token of each part of a Model's input costs today, in USD per
/// million tokens: the rates a cache saving is estimated from. A catalog
/// may list no rate for cache reads or cache writes — models.dev lists no
/// cache-write rate for OpenAI's Models — and a saving then needs it only
/// where the Model's Turns used that part, as a Cost needs a part's rate
/// only where its Usage has tokens of that part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheRates {
    pub input: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl CacheRates {
    /// What reading `cache_read_tokens` from cache saved over sending them
    /// as fresh input, less what writing `cache_write_tokens` to it cost
    /// beyond sending those as fresh input, in USD. Negative where the
    /// writes cost more than the reads saved; absent where tokens of a part
    /// have no rate to price them at.
    pub fn saving_usd(self, cache_read_tokens: u64, cache_write_tokens: u64) -> Option<f64> {
        // What tokens of a part cost beyond fresh input, which a read saves
        // rather than costs.
        let beyond_input = |tokens: u64, rate: Option<f64>| match tokens {
            0 => Some(0.0),
            tokens => Some(tokens as f64 * (rate? - self.input)),
        };
        let read = beyond_input(cache_read_tokens, self.cache_read)?;
        let written = beyond_input(cache_write_tokens, self.cache_write)?;
        Some(-(read + written) / USD_PER_MILLION_TOKENS)
    }

    /// The Lapse Penalty on a context of `context_tokens` cached for no
    /// longer than the Provider's default: what writing it to the cache
    /// afresh costs beyond reading it from a warm one, at the cache-write
    /// rate, or the fresh-input rate where the Provider charges nothing extra
    /// for writes. Absent where the rates list no cache-read price, since how
    /// much a warm read saves is then unknown. [`PromptRates::lapse_penalty`]
    /// is the one way a penalty is forecast from outside.
    fn lapse_penalty(self, context_tokens: u64) -> Option<LapsePenalty> {
        self.penalty_writing_at(context_tokens, self.cache_write.unwrap_or(self.input))
    }

    fn penalty_writing_at(self, context_tokens: u64, written: f64) -> Option<LapsePenalty> {
        let read = self.cache_read?;
        LapsePenalty::from_usd(context_tokens as f64 * (written - read) / USD_PER_MILLION_TOKENS)
    }
}

/// What a Model prices a prompt's input at by how large the prompt is: a tier
/// for each band of prompt sizes, smallest first, where its Provider prices a
/// long context apart. It is the one declaration of a Provider's prices a
/// Lapse Penalty is forecast from and a cache saving estimated at, the latter
/// at its standard tier.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptRates {
    tiers: Vec<PromptRateTier>,
}

/// What is known of the cache a Lapse Penalty is forecast for, beside the
/// context it holds: which write price writing it pays, and the largest
/// prompt the call that wrote it could send, which a Provider pricing by tier
/// prices the call at.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CacheWrite {
    pub price: CacheWritePrice,
    pub prompt_limit_tokens: Option<u64>,
}

/// One band of [`PromptRates`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PromptRateTier {
    /// The largest prompt, in tokens, the tier prices: none for the tier
    /// pricing every prompt larger than the ones before it.
    pub max_prompt_tokens: Option<u64>,
    pub rates: CacheRates,
    /// The cache-write rate, in USD per million tokens, for a cache kept an
    /// hour, where the Provider lists one.
    pub hour_cache_write: Option<f64>,
}

impl PromptRates {
    /// A Model priced the same at every prompt size, its writes at the
    /// default lifetime's price alone.
    pub fn flat(rates: CacheRates) -> Self {
        Self {
            tiers: vec![PromptRateTier {
                max_prompt_tokens: None,
                rates,
                hour_cache_write: None,
            }],
        }
    }

    /// A Model priced by `tiers`, smallest prompts first; none where it
    /// names no tier at all.
    pub fn tiered(tiers: Vec<PromptRateTier>) -> Option<Self> {
        (!tiers.is_empty()).then_some(Self { tiers })
    }

    /// The rates of the standard tier — the smallest prompts' — at which a
    /// cache saving is estimated, since a saving is stated for no particular
    /// prompt size.
    pub fn standard(&self) -> CacheRates {
        self.tiers[0].rates
    }

    /// The Lapse Penalty on a context of `context_tokens` written as `write`
    /// says. It is priced at a tier as the call that wrote the cache was: the
    /// tier whose largest prompt the call's limit falls within, or, where its
    /// limit is unknown, the context — the largest tier where either outgrows
    /// every tier. And it is priced at the write price the write paid: the
    /// default, the hour-long one, or none for one no price is listed for.
    pub fn lapse_penalty(&self, context_tokens: u64, write: CacheWrite) -> Option<LapsePenalty> {
        let sized = write.prompt_limit_tokens.unwrap_or(context_tokens);
        let tier = self
            .tiers
            .iter()
            .find(|tier| {
                tier.max_prompt_tokens
                    .is_none_or(|largest| sized <= largest)
            })
            .or(self.tiers.last())?;
        match write.price {
            CacheWritePrice::Unlisted => None,
            CacheWritePrice::Hour => tier
                .rates
                .penalty_writing_at(context_tokens, tier.hour_cache_write?),
            CacheWritePrice::Default => tier.rates.lapse_penalty(context_tokens),
        }
    }
}

/// The future a Provider runtime answers [`PromptRates`] with.
pub type PromptRatesFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<PromptRates>> + Send + 'a>>;

/// The future a [`CacheRateLookup`] answers with.
pub type CacheRatesFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<CacheRates>> + Send + 'a>>;

/// Where the rates each Provider prices its Models at today are found, as
/// a cache saving is estimated from them. A Server asks its Provider
/// runtimes; a test injects a fixed table.
pub trait CacheRateLookup: Send + Sync {
    /// `model` of `provider`'s rates, absent where its fresh input has no
    /// rate. May wait on a bounded fetch.
    fn cache_rates<'a>(
        &'a self,
        provider: &'a ProviderId,
        model: &'a ModelId,
    ) -> CacheRatesFuture<'a>;
}

/// Best-effort models.dev pricing behind one lookup interface. The source's
/// Provider nesting, USD-per-million units, durable cache, refresh cadence,
/// and failures remain internal; callers only supply a Model and its Usage.
#[derive(Debug)]
pub struct PricingSource {
    cache_path: PathBuf,
    source_endpoint: String,
    refresh_interval: Duration,
    fetch_timeout: Duration,
    /// Built on the first fetch rather than with the source: a client that
    /// honours the system's HTTP proxy asks the system for it as it is
    /// built, which on macOS blocks for most of a second, and a Server builds
    /// its source as it starts.
    http: OnceCell<reqwest::Client>,
    state: Mutex<PricingState>,
}

pub(crate) struct PricingRefresh(tokio::task::JoinHandle<()>);

impl PricingRefresh {
    pub(crate) fn stop(&self) {
        self.0.abort();
    }
}

impl Drop for PricingRefresh {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, Default)]
struct PricingState {
    cache_loaded: bool,
    document: Option<CacheDocument>,
    last_attempted_at_millis: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheDocument {
    last_attempted_at_millis: u64,
    catalog: RateCatalog,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct RateCatalog {
    providers: HashMap<String, HashMap<String, ModelRates>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct ModelRates {
    input: f64,
    output: f64,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
}

impl PricingSource {
    /// Uses the canonical models.dev endpoint, a daily refresh interval, and
    /// stores the normalized rate table under `data_dir` when possible.
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            cache_path: data_dir.as_ref().join(CACHE_FILE),
            source_endpoint: DEFAULT_SOURCE_ENDPOINT.to_owned(),
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            fetch_timeout: DEFAULT_FETCH_TIMEOUT,
            http: OnceCell::new(),
            state: Mutex::new(PricingState::default()),
        }
    }

    /// A source holding `source`, a models.dev table, fresh in memory for the whole of a test:
    /// it never reads a cache or fetches.
    #[cfg(test)]
    pub(crate) fn holding(source: &Value) -> Self {
        let now = now_millis();
        let catalog = RateCatalog::from_models_dev(source).expect("a models.dev table");
        Self {
            cache_path: PathBuf::new(),
            source_endpoint: String::new(),
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            fetch_timeout: DEFAULT_FETCH_TIMEOUT,
            http: OnceCell::new(),
            state: Mutex::new(PricingState {
                cache_loaded: true,
                document: Some(CacheDocument {
                    last_attempted_at_millis: now,
                    catalog,
                }),
                last_attempted_at_millis: Some(now),
            }),
        }
    }

    /// Replaces the models.dev endpoint. Intended for fixture-backed tests and
    /// deployments that mirror the catalog.
    pub fn with_source_endpoint(mut self, source_endpoint: impl Into<String>) -> Self {
        self.source_endpoint = source_endpoint.into();
        self
    }

    /// Fetches with `http` instead of a client of the source's own, which
    /// honours the system's HTTP proxy. Intended for fixture-backed tests,
    /// whose loopback fixtures no proxy stands in front of.
    pub fn with_http_client(mut self, http: reqwest::Client) -> Self {
        self.http = OnceCell::new_with(Some(http));
        self
    }

    /// Replaces the minimum interval between fetch attempts. Failed attempts
    /// are throttled too, so an outage cannot turn lookups into network churn.
    pub fn with_refresh_interval(mut self, refresh_interval: Duration) -> Self {
        self.refresh_interval = refresh_interval;
        self
    }

    /// Bounds one complete source fetch, including its response body. Intended
    /// for millisecond-scale fixture timeouts as well as production tuning.
    pub fn with_fetch_timeout(mut self, fetch_timeout: Duration) -> Self {
        self.fetch_timeout = fetch_timeout;
        self
    }

    /// Fetches the rate table if it is due, so a later lookup reads a warm
    /// cache instead of waiting on the network. Callers run this away from any
    /// path a user is waiting on: the fetch is bounded, but a Turn's output
    /// should never be held behind it.
    pub async fn prime(&self) {
        let _ = self.fetch_catalog().await;
    }

    /// Reads only fresh in-memory rates. Never waits for a fetch or its lock,
    /// loads a disk cache, or starts I/O. Cold, busy, and overdue tables yield
    /// absence so streaming Provider output can always keep moving.
    pub fn estimate_cached(&self, model: &ModelsDevModel, usage: &Usage) -> Option<EstimatedCost> {
        let state = self.state.try_lock().ok()?;
        self.fresh_catalog(&state)?.estimate(model, usage)
    }

    /// [`Self::estimate_cached`] for a Model named without the catalog it is priced in, as an
    /// ACP Provider names one: priced at its maker's rates, in the first of the makers' catalogs
    /// listing it, and in no reseller's.
    pub fn estimate_cached_at_maker(
        &self,
        model: &ModelId,
        usage: &Usage,
    ) -> Option<EstimatedCost> {
        let state = self.state.try_lock().ok()?;
        let catalog = self.fresh_catalog(&state)?;
        let maker = MAKER_CATALOGS
            .into_iter()
            .find(|maker| catalog.lists(maker, model))?;
        catalog.estimate(&ModelsDevModel::new(maker, model.clone()), usage)
    }

    /// Prices a Turn's reading by the per-Share rule ([`ShareEstimate`]) from
    /// only fresh in-memory rates, as [`Self::estimate_cached`] reads them:
    /// each of `shares` — a Model and the part of `usage` the Provider
    /// attributes to it — at its own Model in `selection`'s catalog, and what
    /// they leave of `usage` at `selection`. A cold, busy, or overdue table
    /// prices nothing.
    pub fn estimate_cached_by_share(
        &self,
        selection: &ModelsDevModel,
        usage: &Usage,
        shares: &[(ModelId, Usage)],
    ) -> ShareEstimate {
        let state = self.state.try_lock().ok();
        let catalog = state.as_deref().and_then(|state| self.fresh_catalog(state));
        ShareEstimate::priced(usage, &selection.model, shares, |model, usage| {
            catalog?.price(&selection.provider, model, usage)
        })
    }

    /// The table held in memory, where its last fetch attempt is within the
    /// refresh interval.
    fn fresh_catalog<'a>(&self, state: &'a PricingState) -> Option<&'a RateCatalog> {
        let document = state.document.as_ref()?;
        within_refresh_interval(
            document.last_attempted_at_millis,
            now_millis(),
            self.refresh_interval,
        )
        .then_some(&document.catalog)
    }

    /// Keeps rates current while a consumer is alive. Multiple consumers share
    /// the fetch throttle; dropping the guard cancels this consumer's task.
    pub(crate) fn keep_fresh(self: &std::sync::Arc<Self>) -> PricingRefresh {
        let source = self.clone();
        PricingRefresh(tokio::spawn(async move {
            loop {
                source.prime().await;
                let delay = {
                    let state = source.state.lock().await;
                    let elapsed = now_millis()
                        .saturating_sub(state.last_attempted_at_millis.unwrap_or_default());
                    source
                        .refresh_interval
                        .saturating_sub(Duration::from_millis(elapsed))
                };
                tokio::time::sleep(delay.max(Duration::from_millis(1))).await;
            }
        }))
    }

    /// Prices every reported token part at the Model's own catalog rates;
    /// Reasoning uses the output rate. Unknown Models, missing rates needed by
    /// the Usage, malformed entries, and unavailable first-run catalogs all
    /// yield absence without surfacing a lookup error. May fetch and wait;
    /// streaming callers must use `estimate_cached` instead.
    pub async fn estimate(&self, model: &ModelsDevModel, usage: &Usage) -> Option<EstimatedCost> {
        let catalog = self.fetch_catalog().await?;
        catalog.estimate(model, usage)
    }

    /// The rates the catalog states today for `model`'s input, fresh, read
    /// from cache, and written to it; absent where it does not price the
    /// Model. May fetch and wait, as [`Self::estimate`] does.
    pub async fn cache_rates(&self, model: &ModelsDevModel) -> Option<CacheRates> {
        self.fetch_catalog().await?.cache_rates(model)
    }

    /// [`Self::cache_rates`] for a caller that may poll once and give up, as
    /// a [`ProviderRuntime::prompt_rates`](crate::provider::ProviderRuntime::prompt_rates)
    /// polled under the Session store's lock does: answered at once from a
    /// fresh table held in memory, and otherwise doing nothing — no disk
    /// read, no fetch — before it first yields.
    pub async fn cache_rates_without_blocking(&self, model: &ModelsDevModel) -> Option<CacheRates> {
        if let Ok(state) = self.state.try_lock()
            && let Some(catalog) = self.fresh_catalog(&state)
        {
            return catalog.cache_rates(model);
        }
        tokio::task::yield_now().await;
        self.cache_rates(model).await
    }

    async fn fetch_catalog(&self) -> Option<RateCatalog> {
        let mut state = self.state.lock().await;
        if !state.cache_loaded {
            state.document = read_cache(&self.cache_path);
            state.last_attempted_at_millis = state
                .document
                .as_ref()
                .map(|document| document.last_attempted_at_millis);
            state.cache_loaded = true;
        }

        let attempted_at_millis = now_millis();
        if state.last_attempted_at_millis.is_some_and(|last_attempt| {
            within_refresh_interval(last_attempt, attempted_at_millis, self.refresh_interval)
        }) {
            return state
                .document
                .as_ref()
                .map(|document| document.catalog.clone());
        }

        let fetched = self.fetch_source().await;
        // The lock already serializes fetches. Record only completed attempts
        // so cancelling a consumer cannot throttle its replacement for a day.
        state.last_attempted_at_millis = Some(attempted_at_millis);
        let source = match fetched {
            Some(source) => source,
            None => return self.retain_cache_after_failure(&mut state, attempted_at_millis),
        };
        let catalog = match RateCatalog::from_models_dev(&source) {
            Some(catalog) => catalog,
            None => {
                tracing::warn!("models.dev pricing response has no Model catalog");
                return self.retain_cache_after_failure(&mut state, attempted_at_millis);
            }
        };
        let document = CacheDocument {
            last_attempted_at_millis: attempted_at_millis,
            catalog: catalog.clone(),
        };
        if write_cache(&self.cache_path, &document).is_err() {
            tracing::warn!(path = ?self.cache_path, "failed to cache models.dev pricing");
        }
        state.document = Some(document);
        Some(catalog)
    }

    fn retain_cache_after_failure(
        &self,
        state: &mut PricingState,
        attempted_at_millis: u64,
    ) -> Option<RateCatalog> {
        if let Some(document) = state.document.as_mut() {
            document.last_attempted_at_millis = attempted_at_millis;
            if write_cache(&self.cache_path, document).is_err() {
                tracing::warn!(path = ?self.cache_path, "failed to retain models.dev pricing cache");
            }
        }
        state
            .document
            .as_ref()
            .map(|document| document.catalog.clone())
    }

    /// The client the source fetches with, built off the runtime the first
    /// time one is needed; absent, with a warning, where it cannot be built.
    async fn http(&self) -> Option<&reqwest::Client> {
        self.http
            .get_or_try_init(|| async {
                match tokio::task::spawn_blocking(|| {
                    reqwest::Client::builder()
                        .use_preconfigured_tls(crate::outbound_tls::platform_tls_config(
                            "models.dev pricing",
                        ))
                        .build()
                })
                .await
                {
                    Ok(built) => built.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                }
            })
            .await
            .inspect_err(
                |error| tracing::warn!(%error, "failed to build the models.dev pricing client"),
            )
            .ok()
    }

    async fn fetch_source(&self) -> Option<Value> {
        let fetch = async {
            let Some(http) = self.http().await else {
                return Ok(None);
            };
            http.get(&self.source_endpoint)
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
                .map(Some)
        };
        match tokio::time::timeout(self.fetch_timeout, fetch).await {
            Ok(Ok(source)) => source,
            Ok(Err(error)) => {
                if crate::outbound_tls::untrusted_certificate(&error) {
                    tracing::warn!(
                        "models.dev pricing's certificate is not one this machine's trust store \
                         trusts"
                    );
                } else {
                    tracing::warn!(%error, "failed to fetch models.dev pricing");
                }
                None
            }
            Err(_) => {
                tracing::warn!(timeout = ?self.fetch_timeout, "models.dev pricing fetch timed out");
                None
            }
        }
    }
}

impl RateCatalog {
    fn estimate(&self, model: &ModelsDevModel, usage: &Usage) -> Option<EstimatedCost> {
        let cost = self.price(&model.provider, &model.model, usage)?;
        Some(EstimatedCost { cost })
    }

    /// Whether `provider`'s catalog prices `model`.
    fn lists(&self, provider: &str, model: &ModelId) -> bool {
        self.providers
            .get(provider)
            .is_some_and(|models| models.contains_key(model.as_str()))
    }

    /// What `usage` costs at `model` of `provider`'s catalog.
    fn price(&self, provider: &str, model: &ModelId, usage: &Usage) -> Option<Cost> {
        self.providers
            .get(provider)?
            .get(model.as_str())?
            .price(usage)
    }

    fn cache_rates(&self, model: &ModelsDevModel) -> Option<CacheRates> {
        let rates = self
            .providers
            .get(&model.provider)?
            .get(model.model.as_str())?;
        Some(CacheRates {
            input: rates.input,
            cache_read: rates.cache_read,
            cache_write: rates.cache_write,
        })
    }

    fn from_models_dev(source: &Value) -> Option<Self> {
        let source = source.as_object()?;
        let mut providers = HashMap::new();
        let mut found_catalog = false;
        for (provider_id, provider) in source {
            let Some(models) = provider.get("models").and_then(Value::as_object) else {
                continue;
            };
            found_catalog = true;
            let mut normalized = HashMap::new();
            for (key, model) in models {
                let Some(rates) = model.get("cost").and_then(ModelRates::from_models_dev) else {
                    continue;
                };
                normalized.insert(key.clone(), rates);
                if let Some(id) = model.get("id").and_then(Value::as_str) {
                    normalized.insert(id.to_owned(), rates);
                }
            }
            providers.insert(provider_id.clone(), normalized);
        }
        found_catalog.then_some(Self { providers })
    }
}

impl ModelRates {
    fn from_models_dev(cost: &Value) -> Option<Self> {
        let input = valid_rate(cost.get("input")?)?;
        let output = valid_rate(cost.get("output")?)?;
        let cache_read = optional_rate(cost.get("cache_read"))?;
        let cache_write = optional_rate(cost.get("cache_write"))?;
        Some(Self {
            input,
            output,
            cache_read,
            cache_write,
        })
    }

    fn price(self, usage: &Usage) -> Option<Cost> {
        let usd = [
            priced_tokens(usage.fresh_input_tokens, Some(self.input))?,
            priced_tokens(usage.cache_read_tokens, self.cache_read)?,
            priced_tokens(usage.cache_write_tokens, self.cache_write)?,
            priced_tokens(usage.output_tokens, Some(self.output))?,
            priced_tokens(usage.reasoning_tokens, Some(self.output))?,
        ]
        .into_iter()
        .sum();
        Cost::from_usd(usd)
    }

    fn is_valid(self) -> bool {
        [
            Some(self.input),
            Some(self.output),
            self.cache_read,
            self.cache_write,
        ]
        .into_iter()
        .flatten()
        .all(rate_is_valid)
    }
}

fn valid_rate(value: &Value) -> Option<f64> {
    value.as_f64().filter(|rate| rate_is_valid(*rate))
}

fn optional_rate(value: Option<&Value>) -> Option<Option<f64>> {
    match value {
        Some(value) => valid_rate(value).map(Some),
        None => Some(None),
    }
}

fn priced_tokens(tokens: Option<u64>, rate: Option<f64>) -> Option<f64> {
    let Some(tokens) = tokens else {
        return Some(0.0);
    };
    if tokens == 0 {
        return Some(0.0);
    }
    let usd = tokens as f64 * rate? / USD_PER_MILLION_TOKENS;
    usd.is_finite().then_some(usd)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn within_refresh_interval(
    attempted_at_millis: u64,
    now_millis: u64,
    refresh_interval: Duration,
) -> bool {
    let refresh_millis = u64::try_from(refresh_interval.as_millis()).unwrap_or(u64::MAX);
    now_millis.saturating_sub(attempted_at_millis) < refresh_millis
}

fn read_cache(path: &Path) -> Option<CacheDocument> {
    let bytes = fs::read(path).ok()?;
    let mut document: CacheDocument = serde_json::from_slice(&bytes).ok()?;
    for models in document.catalog.providers.values_mut() {
        models.retain(|_, rates| rates.is_valid());
    }
    Some(document)
}

fn rate_is_valid(rate: f64) -> bool {
    rate.is_finite() && rate >= 0.0
}

fn write_cache(path: &Path, document: &CacheDocument) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(document)?;
    fs::write(path, bytes)?;
    protect_current_user_file(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };

    use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;

    fn openai_model(id: &str) -> ModelsDevModel {
        ModelsDevModel::new("openai", ModelId::new(id))
    }

    /// Long enough that no lookup in a test falls due on its own, however slow
    /// the machine; tests make a refresh due with `let_the_interval_pass`.
    const TEST_REFRESH_INTERVAL: Duration = Duration::from_secs(3600);

    /// Moves the last fetch attempt back past any refresh interval, standing
    /// in for the wait so no assertion races the wall clock.
    async fn let_the_interval_pass(pricing: &PricingSource) {
        let mut state = pricing.state.lock().await;
        state.last_attempted_at_millis = Some(0);
        if let Some(document) = state.document.as_mut() {
            document.last_attempted_at_millis = 0;
        }
    }

    async fn serve_fixture(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind pricing fixture");
        let endpoint = format!("http://{}/api.json", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve pricing fixture");
        });
        (endpoint, server)
    }

    #[tokio::test]
    async fn cancelling_a_fetch_leaves_cached_reads_free_and_a_new_fetch_possible() {
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let handler_entered = entered.clone();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let entered = handler_entered.clone();
                let requests = requests.clone();
                async move {
                    if requests.fetch_add(1, Ordering::SeqCst) == 0 {
                        entered.notify_one();
                        std::future::pending::<()>().await;
                    }
                    Json(json!({"openai":{"models":{"fixture":{"cost":{"input":2,"output":4}}}}}))
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().unwrap();
        let pricing = std::sync::Arc::new(
            PricingSource::new(data_dir.path())
                .with_http_client(crate::runtime::loopback_http_client())
                .with_source_endpoint(endpoint)
                .with_fetch_timeout(Duration::from_millis(500)),
        );
        let source = pricing.clone();
        let prime = tokio::spawn(async move { source.prime().await });
        tokio::time::timeout(Duration::from_millis(200), entered.notified())
            .await
            .unwrap();
        let model = openai_model("fixture");
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };
        assert_eq!(pricing.estimate_cached(&model, &usage), None);
        prime.abort();
        assert!(prime.await.unwrap_err().is_cancelled());
        pricing.prime().await;
        assert_eq!(
            pricing
                .estimate_cached(&model, &usage)
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        server.abort();
    }

    #[tokio::test]
    async fn fixture_rates_price_each_usage_part_and_are_cached_durably() {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let request_count = request_count.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "openai": {
                            "models": {
                                "priced-model": {
                                    "id": "priced-model",
                                    "cost": {
                                        "input": 2.0,
                                        "output": 4.0,
                                        "cache_read": 0.5,
                                        "cache_write": 0.25
                                    }
                                }
                            }
                        },
                        "alternative": {
                            "models": {
                                "priced-model": {
                                    "cost": { "input": 20.0, "output": 40.0 }
                                }
                            }
                        }
                    }))
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path()).with_source_endpoint(endpoint);
        let usage = Usage {
            fresh_input_tokens: Some(1_000_000),
            cache_read_tokens: Some(2_000_000),
            cache_write_tokens: Some(3_000_000),
            output_tokens: Some(4_000_000),
            reasoning_tokens: Some(5_000_000),
            ..Usage::default()
        };

        let estimated = pricing
            .estimate(&openai_model("priced-model"), &usage)
            .await
            .expect("fixture Model has valid rates");

        assert_eq!(estimated.cost(), Cost::from_usd(39.75).unwrap());
        assert_eq!(estimated.basis(), CostBasis::Estimated);
        assert_eq!(
            pricing
                .estimate(
                    &ModelsDevModel::new("alternative", ModelId::new("priced-model")),
                    &Usage {
                        fresh_input_tokens: Some(1_000_000),
                        ..Usage::default()
                    },
                )
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(20.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(data_dir.path().join("models-dev-pricing.json").is_file());
        server.abort();
    }

    #[tokio::test]
    async fn cache_rates_are_the_current_catalog_s_each_part_absent_where_it_lists_none() {
        let app = Router::new().route(
            "/api.json",
            get(|| async {
                Json(json!({
                    "openai": {
                        "models": {
                            "cached-model": {
                                "cost": {
                                    "input": 2.0,
                                    "output": 4.0,
                                    "cache_read": 0.5,
                                    "cache_write": 2.5
                                }
                            },
                            "reads-only": {
                                "cost": { "input": 2.0, "output": 4.0, "cache_read": 0.5 }
                            },
                            "uncached": { "cost": { "input": 2.0, "output": 4.0 } }
                        }
                    }
                }))
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint);
        let rates = |cache_read, cache_write| {
            Some(CacheRates {
                input: 2.0,
                cache_read,
                cache_write,
            })
        };

        assert_eq!(
            pricing.cache_rates(&openai_model("cached-model")).await,
            rates(Some(0.5), Some(2.5))
        );
        assert_eq!(
            pricing.cache_rates(&openai_model("reads-only")).await,
            rates(Some(0.5), None),
            "as models.dev lists OpenAI's Models: no cache-write rate"
        );
        assert_eq!(
            pricing.cache_rates(&openai_model("uncached")).await,
            rates(None, None)
        );
        assert_eq!(pricing.cache_rates(&openai_model("unknown")).await, None);
        server.abort();
    }

    #[tokio::test]
    async fn rates_asked_without_blocking_touch_no_disk_nor_network_before_they_wait() {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async {
                    Json(json!({
                        "openai": { "models": { "cached-model": { "cost": {
                            "input": 2.0, "output": 4.0, "cache_read": 0.5, "cache_write": 2.5,
                        }}}}
                    }))
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint);
        let model = openai_model("cached-model");
        use futures_util::FutureExt;

        assert_eq!(
            pricing.cache_rates_without_blocking(&model).now_or_never(),
            None,
            "with no table held, a single poll answers nothing"
        );
        assert!(
            !pricing.state.lock().await.cache_loaded,
            "nor reads the table on disk"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 0, "nor starts a fetch");

        let rates = pricing.cache_rates_without_blocking(&model).await;
        assert_eq!(rates.map(|rates| rates.cache_write), Some(Some(2.5)));
        assert_eq!(
            pricing.cache_rates_without_blocking(&model).now_or_never(),
            Some(rates),
            "a fresh table held in memory answers at once"
        );
        server.abort();
    }

    /// A source primed from a fixture table listing `cheap` at $1 and
    /// `dear` at $10 a million tokens, in and out, under `openai`.
    async fn primed_by_share_fixture() -> (PricingSource, tempfile::TempDir) {
        let app = Router::new().route(
            "/api.json",
            get(|| async {
                Json(json!({
                    "openai": {
                        "models": {
                            "cheap": { "cost": { "input": 1.0, "output": 1.0 } },
                            "dear": { "cost": { "input": 10.0, "output": 10.0 } }
                        }
                    }
                }))
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        pricing.prime().await;
        server.abort();
        (pricing, data_dir)
    }

    fn fresh(tokens: u64) -> Usage {
        Usage {
            fresh_input_tokens: Some(tokens),
            output_tokens: Some(0),
            ..Usage::default()
        }
    }

    /// A part of a reading a Provider attributes to `model`.
    fn part(model: &str, usage: Usage) -> (ModelId, Usage) {
        (ModelId::new(model), usage)
    }

    fn unpriced_share(model: &str, usage: Usage) -> ModelShare {
        ModelShare {
            model: ModelId::new(model),
            usage,
            cost: None,
            cost_is_partial: false,
        }
    }

    fn priced_share(model: &str, usage: Usage, usd: f64) -> ModelShare {
        ModelShare {
            cost: Cost::from_usd(usd),
            ..unpriced_share(model, usage)
        }
    }

    fn estimated(estimate: &ShareEstimate) -> (Option<Cost>, bool) {
        (
            estimate.cost().map(EstimatedCost::cost),
            estimate.is_partial(),
        )
    }

    #[tokio::test]
    async fn each_share_is_estimated_at_its_own_model_and_only_the_remainder_at_the_selection() {
        let (pricing, _data_dir) = primed_by_share_fixture().await;
        let shares = [
            part("cheap", fresh(1_000_000)),
            part("dear", fresh(1_000_000)),
        ];

        let auto =
            pricing.estimate_cached_by_share(&openai_model("auto"), &fresh(3_000_000), &shares);
        assert_eq!(
            estimated(&auto),
            (Cost::from_usd(11.0), true),
            "the remainder's 1M has no price at `auto`, so the Shares' $11 is partial"
        );
        assert_eq!(
            auto.into_model_shares(),
            vec![
                priced_share("cheap", fresh(1_000_000), 1.0),
                priced_share("dear", fresh(1_000_000), 10.0),
            ]
        );

        let cheap =
            pricing.estimate_cached_by_share(&openai_model("cheap"), &fresh(3_000_000), &shares);
        assert_eq!(
            estimated(&cheap),
            (Cost::from_usd(12.0), false),
            "the remainder at the Selection's $1, and the dear Share at its own $10"
        );
    }

    #[tokio::test]
    async fn a_reading_without_shares_is_estimated_as_one_estimate_at_its_selection() {
        let (pricing, _data_dir) = primed_by_share_fixture().await;
        for (model, usage) in [
            ("dear", fresh(2_000_000)),
            ("dear", Usage::default()),
            ("auto", fresh(2_000_000)),
            ("auto", Usage::default()),
        ] {
            let model = openai_model(model);
            let estimate = pricing.estimate_cached_by_share(&model, &usage, &[]);
            assert_eq!(
                estimate.cost(),
                pricing.estimate_cached(&model, &usage),
                "{model:?} over {usage:?}"
            );
            assert_eq!(
                estimate.is_partial(),
                estimate.cost().is_none(),
                "unpriced only where nothing priced it"
            );
            assert!(estimate.into_model_shares().is_empty());
        }
    }

    #[tokio::test]
    async fn a_share_on_a_model_the_table_does_not_know_is_unpriced_and_leaves_the_estimate_partial()
     {
        let (pricing, _data_dir) = primed_by_share_fixture().await;
        let estimate = pricing.estimate_cached_by_share(
            &openai_model("auto"),
            &fresh(2_000_000),
            &[
                part("mystery", fresh(1_000_000)),
                part("dear", fresh(1_000_000)),
            ],
        );
        assert_eq!(
            estimated(&estimate),
            (Cost::from_usd(10.0), true),
            "the Shares leave nothing to the unpriced Selection; the unknown Share is left out"
        );
        assert_eq!(
            estimate.into_model_shares(),
            vec![
                unpriced_share("mystery", fresh(1_000_000)),
                priced_share("dear", fresh(1_000_000), 10.0),
            ]
        );

        let nothing = pricing.estimate_cached_by_share(
            &openai_model("auto"),
            &fresh(1_000_000),
            &[part("mystery", fresh(1_000_000))],
        );
        assert_eq!(estimated(&nothing), (None, true), "nothing priced any part");
    }

    #[tokio::test]
    async fn shares_stating_more_than_the_reading_are_priced_at_what_is_left_of_it() {
        let (pricing, _data_dir) = primed_by_share_fixture().await;
        let estimate = pricing.estimate_cached_by_share(
            &openai_model("cheap"),
            &fresh(1_500_000),
            &[
                part("dear", fresh(1_000_000)),
                part("dear", fresh(1_000_000)),
            ],
        );
        assert_eq!(estimated(&estimate), (Cost::from_usd(15.0), false));
        assert_eq!(
            estimate.into_model_shares(),
            vec![
                priced_share("dear", fresh(1_000_000), 10.0),
                priced_share("dear", fresh(500_000), 5.0),
            ],
            "each Share states the part it was priced at"
        );
    }

    #[test]
    fn a_cold_table_prices_no_share() {
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path());
        let estimate = pricing.estimate_cached_by_share(
            &openai_model("cheap"),
            &fresh(2_000_000),
            &[part("cheap", fresh(1_000_000))],
        );
        assert_eq!(estimated(&estimate), (None, true));
    }

    #[test]
    fn a_saving_needs_a_part_s_rate_only_where_tokens_of_that_part_were_used() {
        let reads_only = CacheRates {
            input: 2.0,
            cache_read: Some(0.5),
            cache_write: None,
        };

        assert_eq!(reads_only.saving_usd(1_000_000, 0), Some(1.5));
        assert_eq!(reads_only.saving_usd(1_000_000, 1), None);
        let priced = CacheRates {
            cache_write: Some(2.5),
            ..reads_only
        };
        assert_eq!(priced.saving_usd(1_000_000, 2_000_000), Some(1.5 - 1.0));
    }

    #[test]
    fn a_lapse_penalty_is_the_write_over_the_read_and_falls_back_to_fresh_input() {
        let usd = |rates: CacheRates, tokens| rates.lapse_penalty(tokens).map(LapsePenalty::as_usd);
        let writes_charged = CacheRates {
            input: 3.0,
            cache_read: Some(0.3),
            cache_write: Some(3.75),
        };
        assert_eq!(usd(writes_charged, 400_000), Some(1.38));
        assert_eq!(usd(writes_charged, 0), Some(0.0));
        let writes_free = CacheRates {
            cache_write: None,
            ..writes_charged
        };
        assert_eq!(usd(writes_free, 1_000_000), Some(2.7));
        let reads_unpriced = CacheRates {
            cache_read: None,
            ..writes_charged
        };
        assert_eq!(usd(reads_unpriced, 1_000_000), None);
    }

    #[test]
    fn a_lapse_penalty_is_priced_at_the_tier_its_context_falls_in_and_its_caches_write_price() {
        let standard = CacheRates {
            input: 2.0,
            cache_read: Some(0.2),
            cache_write: Some(2.5),
        };
        let long_context = CacheRates {
            input: 4.0,
            cache_read: Some(0.4),
            cache_write: Some(5.0),
        };
        let rates = PromptRates::tiered(vec![
            PromptRateTier {
                max_prompt_tokens: Some(200_000),
                rates: standard,
                hour_cache_write: Some(4.0),
            },
            PromptRateTier {
                max_prompt_tokens: Some(1_000_000),
                rates: long_context,
                hour_cache_write: None,
            },
        ])
        .expect("two tiers");
        let usd = |tokens, price| {
            rates
                .lapse_penalty(
                    tokens,
                    CacheWrite {
                        price,
                        prompt_limit_tokens: None,
                    },
                )
                .map(LapsePenalty::nano_usd)
        };
        // 100,000 tokens at $2.50 written less $0.20 read, a million.
        assert_eq!(usd(100_000, CacheWritePrice::Default), Some(230_000_000));
        // An hour's cache is written at its own price.
        assert_eq!(usd(100_000, CacheWritePrice::Hour), Some(380_000_000));
        // With no limit known, a context past the standard tier is priced at
        // the long one.
        assert_eq!(usd(500_000, CacheWritePrice::Default), Some(2_300_000_000));
        // Past every tier, the largest; and no price is listed for a write
        // of no listed price, nor an hour's at the long tier.
        assert_eq!(
            usd(2_000_000, CacheWritePrice::Default),
            Some(9_200_000_000)
        );
        assert_eq!(usd(100_000, CacheWritePrice::Unlisted), None);
        assert_eq!(usd(500_000, CacheWritePrice::Hour), None);
        // A call able to send a long context is priced at the long tier
        // however little it holds, and one limited to the standard tier at it.
        let limited = |limit| {
            rates
                .lapse_penalty(
                    100_000,
                    CacheWrite {
                        price: CacheWritePrice::Default,
                        prompt_limit_tokens: Some(limit),
                    },
                )
                .map(LapsePenalty::nano_usd)
        };
        assert_eq!(limited(1_000_000), Some(460_000_000));
        assert_eq!(limited(200_000), Some(230_000_000));
        assert_eq!(
            PromptRates::flat(standard).lapse_penalty(
                100_000,
                CacheWrite {
                    price: CacheWritePrice::Hour,
                    prompt_limit_tokens: None,
                }
            ),
            None,
            "a flat schedule lists no hour's write price"
        );
    }

    #[tokio::test]
    async fn unknown_and_malformed_rates_degrade_to_absent_cost() {
        let app = Router::new().route(
            "/api.json",
            get(|| async {
                Json(json!({
                    "openai": {
                        "models": {
                            "negative-rate": {
                                "cost": { "input": -1.0, "output": 4.0 }
                            },
                            "non-numeric-rate": {
                                "cost": { "input": "NaN", "output": 4.0 }
                            },
                            "unrepresentable-cost": {
                                "cost": { "input": 1e308, "output": 4.0 }
                            }
                        }
                    }
                }))
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint);
        let ordinary_usage = Usage {
            fresh_input_tokens: Some(100),
            ..Usage::default()
        };

        assert_eq!(
            pricing
                .estimate(&openai_model("unknown-model"), &ordinary_usage)
                .await,
            None
        );
        assert_eq!(
            pricing
                .estimate(&openai_model("negative-rate"), &ordinary_usage)
                .await,
            None
        );
        assert_eq!(
            pricing
                .estimate(&openai_model("non-numeric-rate"), &ordinary_usage)
                .await,
            None
        );
        assert_eq!(
            pricing
                .estimate(
                    &openai_model("unrepresentable-cost"),
                    &Usage {
                        fresh_input_tokens: Some(u64::MAX),
                        ..Usage::default()
                    },
                )
                .await,
            None
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_fresh_durable_cache_is_reused_after_restart_without_fetching() {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let request_count = request_count.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "openai": {
                            "models": {
                                "cached-model": {
                                    "cost": { "input": 2.0, "output": 4.0 }
                                }
                            }
                        }
                    }))
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };
        let first = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint.clone());
        assert_eq!(
            first
                .estimate(&openai_model("cached-model"), &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        server.abort();
        let _ = server.await;

        let restarted = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint);
        assert_eq!(
            restarted
                .estimate(&openai_model("cached-model"), &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refresh_honors_the_injected_interval_and_reuses_the_cache_between_lookups() {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let input_rate = Arc::new(AtomicU64::new(2));
        let served_rate = input_rate.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let request_count = request_count.clone();
                let served_rate = served_rate.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "openai": {
                            "models": {
                                "changing-model": {
                                    "cost": {
                                        "input": served_rate.load(Ordering::SeqCst),
                                        "output": 4.0
                                    }
                                }
                            }
                        }
                    }))
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        let model = openai_model("changing-model");
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };

        assert_eq!(pricing.estimate_cached(&model, &usage), None);
        assert_eq!(requests.load(Ordering::SeqCst), 0, "cold reads never fetch");

        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(
            pricing
                .estimate_cached(&model, &usage)
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        input_rate.store(6, Ordering::SeqCst);
        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        let_the_interval_pass(&pricing).await;
        assert_eq!(pricing.estimate_cached(&model, &usage), None);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "overdue reads never refresh"
        );
        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(3.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn a_failed_refresh_leaves_the_cached_table_standing() {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let failing = Arc::new(AtomicBool::new(false));
        let should_fail = failing.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let request_count = request_count.clone();
                let should_fail = should_fail.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    if should_fail.load(Ordering::SeqCst) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    Json(json!({
                        "openai": {
                            "models": {
                                "stale-model": {
                                    "cost": { "input": 2.0, "output": 4.0 }
                                }
                            }
                        }
                    }))
                    .into_response()
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint.clone())
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        let model = openai_model("stale-model");
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };

        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        failing.store(true, Ordering::SeqCst);
        let_the_interval_pass(&pricing).await;
        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        let restarted = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        assert_eq!(
            restarted
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn first_run_offline_times_out_to_absent_cost_without_repeated_fetches() {
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let request_count = request_count.clone();
                async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    std::future::pending::<StatusCode>().await
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_fetch_timeout(Duration::from_millis(20));
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };

        assert_eq!(
            pricing
                .estimate(&openai_model("offline-model"), &usage)
                .await,
            None
        );
        assert_eq!(
            pricing
                .estimate(&openai_model("offline-model"), &usage)
                .await,
            None
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(!data_dir.path().join(CACHE_FILE).exists());
        server.abort();
    }

    #[tokio::test]
    async fn a_structurally_malformed_refresh_does_not_replace_the_cached_table() {
        let malformed = Arc::new(AtomicBool::new(false));
        let serve_malformed = malformed.clone();
        let app = Router::new().route(
            "/api.json",
            get(move || {
                let serve_malformed = serve_malformed.clone();
                async move {
                    if serve_malformed.load(Ordering::SeqCst) {
                        Json(json!({ "unexpected": "document" }))
                    } else {
                        Json(json!({
                            "openai": {
                                "models": {
                                    "preserved-model": {
                                        "cost": { "input": 2.0, "output": 4.0 }
                                    }
                                }
                            }
                        }))
                    }
                }
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        let model = openai_model("preserved-model");
        let usage = Usage {
            fresh_input_tokens: Some(500_000),
            ..Usage::default()
        };

        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        malformed.store(true, Ordering::SeqCst);
        let_the_interval_pass(&pricing).await;
        assert_eq!(
            pricing
                .estimate(&model, &usage)
                .await
                .map(EstimatedCost::cost),
            Cost::from_usd(1.0)
        );
        server.abort();
    }

    /// A Model a Provider names without the catalog it is priced in is priced at its maker's own
    /// rates: in no reseller's, even one listing it, and nowhere where no maker lists it.
    #[tokio::test]
    async fn a_model_named_without_a_catalog_is_priced_at_its_makers_rates() {
        let app = Router::new().route(
            "/api.json",
            get(|| async {
                Json(json!({
                    "alibaba": { "models": { "glm-9": { "cost": { "input": 5.0, "output": 5.0 } } } },
                    "zai": { "models": { "glm-9": { "cost": { "input": 1.0, "output": 1.0 } } } },
                    "google": { "models": { "gemini-9": { "cost": { "input": 3.0, "output": 15.0 } } } },
                    "openrouter": { "models": { "resold-9": { "cost": { "input": 2.0, "output": 2.0 } } } }
                }))
            }),
        );
        let (endpoint, server) = serve_fixture(app).await;
        let data_dir = tempfile::tempdir().expect("create data directory");
        let pricing = PricingSource::new(data_dir.path())
            .with_http_client(crate::runtime::loopback_http_client())
            .with_source_endpoint(endpoint)
            .with_refresh_interval(TEST_REFRESH_INTERVAL);
        pricing.prime().await;
        server.abort();
        let at_maker = |model: &str| {
            pricing
                .estimate_cached_at_maker(&ModelId::new(model), &fresh(1_000_000))
                .map(EstimatedCost::cost)
        };

        assert_eq!(at_maker("gemini-9"), Cost::from_usd(3.0));
        assert_eq!(
            at_maker("glm-9"),
            Cost::from_usd(1.0),
            "its maker's, not a reseller's"
        );
        assert_eq!(at_maker("resold-9"), None, "listed by no maker");
        assert_eq!(at_maker("default"), None);
    }
}
