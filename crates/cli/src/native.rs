//! What `serve` needs to send native requests: storage, the spend ledger, the
//! run coordinator and the selected connection's transport and prices.

use std::{ffi::OsString, path::Path, sync::Arc, time::Duration};

use axum::Router;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Clock, InstallationConfig, Limit, LimitScope, ProjectId, RunStore,
    capability::Registry,
    config::{Connection, Endpoint, LOCAL_PROVIDER, MOCK_PROVIDER, OPENAI_PROVIDER},
};
use zipthink_eval::{
    jobs::{Capture, JobQueue, Jobs, JobsParts, PaidDeps, SuiteSource, Variants},
    score::JudgeSettings,
    variants::Models,
};
use zipthink_fixtures::{MockServer, Scenario, Script};
use zipthink_providers::{Transport, environment_lookup};
use zipthink_runtime::{Class, Coordinator, Limits, Scheduler};
use zipthink_server::{
    Controls, ControlsParts, LiveRoute, Messages, MessagesParts, Operations, OperationsParts,
    Planner, Playground, PlaygroundParts, Policies, Promotions, SelectedTarget, allowance_routes,
    chat_routes, compare_routes, content_routes, control_api, messages_routes, playground_routes,
    privacy_routes, promotion_routes, reports_routes, responses_routes, reviews_routes,
    trace_routes,
};
use zipthink_store::{CaptureSettings, ContentStore, Persistence, SqliteStore, resolve};

/// Where metadata and captured content live, beside the configuration file.
pub const DATA_DIRECTORY: &str = "data";
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);
/// The newest reviewed sheets. A landed sheet is never edited.
const ANTHROPIC_PRICES: &str = include_str!("../../../config/prices/anthropic-2026-12-24.json");
const OPENAI_PRICES: &str = include_str!("../../../config/prices/openai-2026-12-25.json");
const SYNTHETIC_PRICES: &str = include_str!("../../../config/prices/synthetic.json");
/// What the built-in mock answers to every message, without streaming.
const MOCK_SCENARIO: &str = r#"{"version":1,"name":"built-in-mock","repeat":true,"steps":[{
    "id":"reply","method":"POST","path":"/v1/messages","response":{
    "headers":{"content-type":"application/json"},
    "chunks":[{"text":"{\"id\":\"msg_mock\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"mock-small\",\"content\":[{\"type\":\"text\",\"text\":\"This is the built-in ZipThink mock. No model was called.\"}],\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":10,\"output_tokens\":12}}"}]}}]}"#;

/// What the built-in mock answers to every OpenAI request, without streaming.
const MOCK_OPENAI_SCENARIO: &str = r#"{"version":1,"name":"built-in-mock-openai","repeat":true,"steps":[{
    "id":"reply","method":"POST","path":"/v1/chat/completions","required":false,"response":{
    "headers":{"content-type":"application/json"},
    "chunks":[{"text":"{\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion\",\"created\":0,\"model\":\"mock-small\",\"choices\":[{\"index\":0,\"message\":{\"role\":\"assistant\",\"content\":\"This is the built-in ZipThink mock. No model was called.\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":12,\"total_tokens\":22}}"}]}},{
    "id":"responses","method":"POST","path":"/v1/responses","required":false,"response":{
    "headers":{"content-type":"application/json"},
    "chunks":[{"text":"{\"id\":\"resp_mock\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"mock-small\",\"output\":[{\"id\":\"msg_mock\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"This is the built-in ZipThink mock. No model was called.\",\"annotations\":[]}]}],\"usage\":{\"input_tokens\":10,\"output_tokens\":12,\"total_tokens\":22}}"}]}}]}"#;

pub struct Native {
    messages: Arc<Messages>,
    /// The Chat Completions route, if `openai` names a connection.
    chat: Option<Arc<Messages>>,
    /// The Responses route of the same connection.
    responses: Option<Arc<Messages>>,
    openai_mock: Option<MockServer>,
    jobs: Arc<Jobs>,
    content: Option<Arc<ContentStore>>,
    store: Option<Arc<SqliteStore>>,
    cleanup: Option<JoinHandle<()>>,
    clock: Arc<dyn Clock>,
    /// The mock provider of a selected mock connection that names no address.
    mock: Option<MockServer>,
    controls: Arc<Controls>,
    playground: Arc<Playground>,
    /// The mocks of the playground's example.
    examples: [MockServer; 2],
    scheduler: Scheduler,
    project: ProjectId,
    ledger: Option<Ledger>,
}

/// The playground's answer: a diagnosis of the sample CI log, whatever is sent.
const EXAMPLE_ANSWER: [&str; 10] = [
    "Built-in example. No model is called.\n",
    "This example always diagnoses the sample CI log, whatever you send.\n\n",
    "Why CI failed: the test step (npm test) exited with code 1 ",
    "because the environment variable API_BASE_URL is unset.\n",
    "Location: config/test.ts:17:9 (log lines 81 to 83).\n",
    "The repeated source map warnings are not the cause.\n\n",
    "The fix is not confirmed. ",
    "Setting API_BASE_URL for the CI test job is the likely fix, ",
    "but nobody has run it, ",
    "and no file was edited.",
];
/// Between two pieces of the streamed answer, so that it can be cancelled.
const EXAMPLE_DELAY_MS: u64 = 250;

/// The installation's stores, ledger and comparison jobs, with no worker
/// started and no listener but a built-in mock's.
pub struct Installation {
    pub jobs: Arc<Jobs>,
    runs: Arc<dyn RunStore>,
    ledger: Option<Ledger>,
    content: Option<Arc<ContentStore>>,
    capturing: bool,
    store: Option<Arc<SqliteStore>>,
    pub connection: Connection,
    price_connection: &'static str,
    prices: RateSheet,
    /// The mock provider of a selected mock connection that names no address.
    mock: Option<MockServer>,
    /// The one admission queue of this process.
    scheduler: Scheduler,
}

impl Installation {
    /// Whether jobs and spend outlive the process.
    pub fn is_durable(&self) -> bool {
        self.store.is_some()
    }

    /// Waits for the jobs' writes and closes the store.
    pub async fn close(self) {
        let Self {
            jobs,
            runs,
            ledger,
            content,
            store,
            mock,
            ..
        } = self;
        jobs.stop().await;
        drop(mock);
        drop((jobs, runs, ledger, content));
        if let Some(store) = store.and_then(Arc::into_inner) {
            store.close().await;
        }
    }
}

/// Opens the stores in the configured mode and applies the configured project
/// spend limit. Nothing is sent.
pub async fn installation(
    path: &Path,
    config: &InstallationConfig,
    env: &dyn Fn(&str) -> Option<OsString>,
    clock: Arc<dyn Clock>,
) -> Result<Installation, String> {
    let policy = config.effective_policy().policy().clone();
    let connection = config
        .connection(config.selected.as_str())
        .ok_or("the selected connection does not exist")?;

    let directory = path.parent().unwrap_or(Path::new(".")).join(DATA_DIRECTORY);
    let capture = capture_settings(config, env);
    let persistence = resolve(&policy, &directory, capture, clock.clone())
        .await
        .map_err(|error| format!("storage: {error}"))?;
    let (runs, store, content, capturing): (Arc<dyn RunStore>, _, _, _) = match persistence {
        Persistence::NoStorage(memory) => (memory, None, None, false),
        Persistence::Metadata(store, content) => (store.clone(), Some(store), Some(content), false),
        Persistence::Capture(store, content) => (store.clone(), Some(store), Some(content), true),
    };
    // Without storage there is no ledger, and every priced call is refused.
    let ledger = match &store {
        None => None,
        Some(store) => {
            let failed = |_| "cannot open the spend ledger".to_string();
            let ledger = Ledger::open(store.clone(), clock.clone())
                .await
                .map_err(failed)?;
            // Applied at every start, so that lowering it takes effect.
            let limit = Limit::Cap(config.project_spend_limit);
            ledger
                .set_limit(config.project.clone(), LimitScope::Project, limit)
                .await
                .map_err(failed)?;
            Some(ledger)
        }
    };

    let mut connection = connection.clone();
    let mock = built_in_address(&mut connection, MOCK_SCENARIO, clock.clone()).await?;
    let (price_connection, sheet) = price_sheet(&connection);
    let prices = RateSheet::parse(sheet).map_err(|_| "a built-in price sheet is invalid")?;
    // Live requests and comparison jobs share these limits. Jobs cannot use
    // the permits kept for live requests.
    let mut limits = Limits::default();
    let set = config.limits;
    limits.global = set.global.unwrap_or(limits.global);
    limits.project = set.project.unwrap_or(limits.project);
    limits.provider = set.provider.unwrap_or(limits.provider);
    let scheduler = Scheduler::new(clock.clone(), limits);
    let queue = match &store {
        Some(store) => JobQueue::durable(store.clone(), clock.clone()),
        None => JobQueue::memory(clock.clone())
            .await
            .map_err(|error| format!("comparison jobs: {error}"))?,
    };
    // A paid job needs a ledger that outlives the process. A local connection
    // has no prices, so a job cannot run it as if it had.
    let local = connection.provider.as_str() == LOCAL_PROVIDER;
    let paid = match (&ledger, Transport::new(&connection, environment_lookup())) {
        (Some(ledger), Ok(transport)) if !local => Some(PaidDeps {
            coordinator: Coordinator::new(clock.clone(), Some(ledger.clone()))
                .with_scheduler(scheduler.clone(), Class::Job),
            ledger: ledger.clone(),
            runs: runs.clone(),
            transport,
            prices: prices.clone(),
            price_connection: price_connection.into(),
            connection: config.selected.clone(),
            policy: Arc::new(policy.clone()),
        }),
        _ => None,
    };
    let beside = path.parent().unwrap_or(Path::new("."));
    let suites = config.approved_suites.iter().map(|suite| SuiteSource {
        directory: beside.join(&suite.path),
        digest: suite.digest.clone(),
    });
    let models = Models {
        main: config.main_model.as_ref().map(|m| m.as_str().to_owned()),
        cheap: config.cheap_model.as_ref().map(|m| m.as_str().to_owned()),
    };
    let jobs = Jobs::new(JobsParts {
        project: config.project.clone(),
        queue,
        suites: suites.collect(),
        variants: Variants::builtin(),
        paid,
        clock: clock.clone(),
    });
    let mut jobs = jobs.with_models(models);
    if local {
        jobs = jobs.without_paid("local_connection_not_priced");
    }
    if let (true, Some(content)) = (capturing, &content) {
        jobs = jobs.with_capture(Capture {
            content: content.clone(),
            runs: runs.clone(),
            policy: Arc::new(policy.clone()),
        });
    }
    if let Some(judge) = &config.judge {
        jobs = jobs.with_judge(JudgeSettings {
            model: judge.model.as_str().to_owned(),
            threshold: judge.min_agreement,
            budget: judge.budget,
        });
    }
    let jobs = Arc::new(jobs);
    Ok(Installation {
        jobs,
        runs,
        ledger,
        content,
        capturing,
        store,
        connection,
        price_connection,
        prices,
        mock,
        scheduler,
    })
}

/// [`installation`], with the job workers started and the native routes.
pub async fn open(
    path: &Path,
    config: &InstallationConfig,
    registry: Registry,
    env: &dyn Fn(&str) -> Option<OsString>,
    clock: Arc<dyn Clock>,
) -> Result<Native, String> {
    let policy = config.effective_policy().policy().clone();
    let Installation {
        jobs,
        runs,
        ledger,
        content,
        capturing,
        store,
        connection,
        price_connection,
        prices,
        mock,
        scheduler,
    } = installation(path, config, env, clock.clone()).await?;

    let planner = Planner::new(
        config,
        registry.clone(),
        prices.clone(),
        price_connection,
        clock.clone(),
    )
    .ok_or("the selected connection does not exist")?;
    let controls = Controls::open(ControlsParts {
        project: config.project.clone(),
        policy: config.effective_policy().clone(),
        planner,
        store: store.clone(),
        clock: clock.clone(),
    })
    .await;
    let controls = match &store {
        None => controls,
        Some(store) => {
            // A stored policy that cannot be read must not become a looser one.
            let policies = Policies::open(config, registry.clone(), store.clone(), clock.clone())
                .await
                .map_err(|_| "cannot read the workload policies".to_string())?;
            // The route as configured: a built-in mock is given an address
            // only after this.
            let route = config
                .connection(config.selected.as_str())
                .map(|c| LiveRoute::of(c, prices.version()))
                .ok_or("the selected connection does not exist")?;
            let promotions = Promotions::open(
                config.project.clone(),
                route,
                registry.clone(),
                store.clone(),
                clock.clone(),
            )
            .await
            .map_err(|_| "cannot read the promotion records".to_string())?;
            let policies = policies.with_promotions(promotions);
            controls.with_policies(Arc::new(policies))
        }
    };
    let controls = Arc::new(controls);
    let examples = [
        built_in_mock(&example_scenario(false), clock.clone()).await?,
        built_in_mock(&example_scenario(true), clock.clone()).await?,
    ];
    let parts = MessagesParts {
        coordinator: Coordinator::new(clock.clone(), ledger.clone())
            .with_scheduler(scheduler.clone(), Class::Live),
        store: runs.clone(),
        capture: content.clone().filter(|_| capturing),
        // A connection without an origin refuses each request, not the start.
        transport: Transport::new(&connection, environment_lookup()).ok(),
        provider: connection.provider.as_str().into(),
        prices: prices.clone(),
        price_connection: price_connection.into(),
        policy,
        registry: registry.clone(),
        // Nothing in this command stores tool-call metadata yet.
        sink: None,
        clock: clock.clone(),
    };
    // Its own connection, transport and prices; everything else is shared.
    let openai = config.openai.as_ref();
    let (chat, responses, openai_mock) = match openai
        .and_then(|alias| config.connection(alias.as_str()))
    {
        None => (None, None, None),
        Some(configured) => {
            let mut named = configured.clone();
            let mock = built_in_address(&mut named, MOCK_OPENAI_SCENARIO, clock.clone()).await?;
            let (price_connection, sheet) = price_sheet(&named);
            let prices =
                RateSheet::parse(sheet).map_err(|_| "a built-in price sheet is invalid")?;
            let openai_parts = || MessagesParts {
                coordinator: Coordinator::new(clock.clone(), ledger.clone())
                    .with_scheduler(scheduler.clone(), Class::Live),
                store: parts.store.clone(),
                capture: parts.capture.clone(),
                transport: Transport::new(&named, environment_lookup()).ok(),
                provider: named.provider.as_str().into(),
                prices: prices.clone(),
                price_connection: price_connection.into(),
                policy: parts.policy.clone(),
                registry: parts.registry.clone(),
                sink: None,
                clock: clock.clone(),
            };
            let chat_parts = openai_parts();
            if let Some(transport) = &chat_parts.transport {
                transport.warm();
            }
            let chat = Messages::chat_completions(chat_parts, Some(controls.clone()));
            let responses = Messages::responses(
                openai_parts(),
                Some(controls.clone()),
                configured,
                store.clone(),
            );
            (Some(chat), Some(responses), mock)
        }
    };
    let messages = Messages::controlled(parts, controls.clone());
    // The built-in mock is the example already.
    let selected = mock.is_none().then(|| SelectedTarget {
        connection,
        messages: messages.clone(),
        prices,
        billing: price_connection.into(),
        secrets: environment_lookup(),
    });
    let playground = Playground::new(PlaygroundParts {
        scheduler: scheduler.clone(),
        controls: controls.clone(),
        registry,
        clock: clock.clone(),
        store: runs,
        ledger: ledger.clone(),
        capture: content.clone().filter(|_| capturing),
        example: [examples[0].addr(), examples[1].addr()],
        selected,
    })
    .ok_or("cannot set up the built-in example")?;
    let cleanup = content
        .clone()
        .map(|content| tokio::spawn(async move { content.run_cleanup(CLEANUP_INTERVAL).await }));
    Ok(Native {
        messages,
        chat,
        responses,
        openai_mock,
        jobs,
        content,
        store,
        cleanup,
        clock,
        mock,
        controls,
        playground,
        examples,
        scheduler,
        project: config.project.clone(),
        ledger,
    })
}

fn example_scenario(streamed: bool) -> String {
    let usage = json!({ "input_tokens": 10, "output_tokens": 80 });
    let message = |content: Value, stop: Value| {
        json!({
            "id": "msg_example", "type": "message", "role": "assistant",
            "model": "built-in-example", "content": content, "stop_reason": stop, "usage": usage,
        })
    };
    let (content_type, chunks) = if streamed {
        let event = |delay: u64, data: Value| {
            let name = data["type"].as_str().unwrap_or_default();
            json!({ "delay_ms": delay, "text": format!("event: {name}\ndata: {data}\n\n") })
        };
        let start = message(json!([]), Value::Null);
        let mut chunks = vec![
            event(0, json!({ "type": "message_start", "message": start })),
            event(
                0,
                json!({ "type": "content_block_start", "index": 0,
                    "content_block": { "type": "text", "text": "" } }),
            ),
        ];
        chunks.extend(EXAMPLE_ANSWER.iter().map(|text| {
            event(
                EXAMPLE_DELAY_MS,
                json!({ "type": "content_block_delta", "index": 0,
                    "delta": { "type": "text_delta", "text": text } }),
            )
        }));
        chunks.extend([
            event(0, json!({ "type": "content_block_stop", "index": 0 })),
            event(
                0,
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" },
                    "usage": { "output_tokens": 80 } }),
            ),
            event(0, json!({ "type": "message_stop" })),
        ]);
        ("text/event-stream", chunks)
    } else {
        let content = json!([{ "type": "text", "text": EXAMPLE_ANSWER.concat() }]);
        let body = message(content, json!("end_turn")).to_string();
        ("application/json", vec![json!({ "text": body })])
    };
    json!({ "version": 1, "name": "built-in-example", "repeat": true, "steps": [{
        "id": "reply", "method": "POST", "path": "/v1/messages",
        "response": { "headers": { "content-type": content_type }, "chunks": chunks },
    }] })
    .to_string()
}

async fn built_in_mock(scenario: &str, clock: Arc<dyn Clock>) -> Result<MockServer, String> {
    let failed = || "cannot start the built-in mock".to_string();
    let scenario = Scenario::from_json(scenario.as_bytes()).map_err(|_| failed())?;
    let script = Script::new(scenario).map_err(|_| failed())?;
    MockServer::bind(script, clock, ([127, 0, 0, 1], 0).into())
        .await
        .map_err(|_| failed())
}

/// Gives a mock connection that names no address one in this process, on a
/// loopback port of its own.
async fn built_in_address(
    connection: &mut Connection,
    scenario: &str,
    clock: Arc<dyn Clock>,
) -> Result<Option<MockServer>, String> {
    if connection.provider.as_str() != MOCK_PROVIDER || connection.base_url.is_some() {
        return Ok(None);
    }
    let server = built_in_mock(scenario, clock).await?;
    connection.base_url = Endpoint::parse(&format!("http://{}", server.addr()));
    Ok(Some(server))
}

/// The billing route and price rows of a connection. Another provider has none.
fn price_sheet(connection: &Connection) -> (&'static str, &'static str) {
    match connection.provider.as_str() {
        MOCK_PROVIDER => ("mock", SYNTHETIC_PRICES),
        "anthropic" => ("anthropic-api", ANTHROPIC_PRICES),
        // The listed rates are for this host; regional hosts charge more.
        OPENAI_PROVIDER
            if connection.base_url.as_ref().is_some_and(|url| {
                url.https && url.host == "api.openai.com" && url.port == 443
            }) =>
        {
            ("openai-api", OPENAI_PRICES)
        }
        _ => ("unpriced", SYNTHETIC_PRICES),
    }
}

fn capture_settings(
    config: &InstallationConfig,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<CaptureSettings> {
    let key_ref = config.capture_key_env.clone()?;
    // The server's own keys never enter captured content.
    let secrets = config
        .connections
        .iter()
        .filter_map(|c| c.env.as_deref())
        .chain(config.api_key_env.as_deref())
        .filter_map(env)
        .filter_map(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
        .collect();
    Some(CaptureSettings {
        key_ref,
        keys: Arc::new(|name| std::env::var_os(name)),
        ttl: CaptureSettings::DEFAULT_TTL,
        secrets,
    })
}

impl Native {
    pub fn storage(&self) -> Option<Arc<SqliteStore>> {
        self.store.clone()
    }
    /// Routes for the gateway's local router: preview and the bypass switch.
    pub fn local_routes(&self) -> Router {
        control_api(self.controls.clone())
    }

    /// What the operations screen, the metrics route and the alerts read.
    pub fn operations(&self, ready: bool, export: bool) -> Arc<Operations> {
        Operations::new(OperationsParts {
            project: self.project.clone(),
            scheduler: self.scheduler.clone(),
            store: self.store.clone(),
            ledger: self.ledger.clone(),
            content: self.content.clone(),
            controls: self.controls.clone(),
            clock: self.clock.clone(),
            ready,
            export,
        })
    }

    /// Routes for the gateway's native router.
    pub fn native_routes(&self) -> Router {
        messages_routes(self.messages.clone())
            .merge(chat_routes(self.chat.clone()))
            .merge(responses_routes(self.responses.clone()))
    }

    /// Routes for the gateway's control router.
    pub fn control_routes(&self, config: &InstallationConfig) -> Option<Router> {
        let content = self
            .content
            .clone()
            .map_or_else(Router::new, content_routes);
        let allowances = allowance_routes(config, self.store.clone(), self.clock.clone())?;
        let traces = trace_routes(self.store.clone(), self.clock.clone())?;
        let compare = compare_routes(self.jobs.clone());
        let reviews = reviews_routes(self.jobs.clone());
        let reports = reports_routes(self.jobs.clone());
        let compare = compare.merge(reviews).merge(reports);
        let privacy = privacy_routes(config, self.content.clone());
        let content = content.merge(privacy);
        let content = content.merge(playground_routes(self.playground.clone()));
        let promotions = promotion_routes(self.controls.clone(), self.jobs.clone());
        let content = content.merge(promotions);
        Some(content.merge(traces).merge(allowances).merge(compare))
    }

    /// Its permits, queues and counters.
    pub fn scheduler(&self) -> Scheduler {
        self.scheduler.clone()
    }

    /// The comparison jobs, to halt when a shutdown begins.
    pub fn jobs(&self) -> Arc<Jobs> {
        self.jobs.clone()
    }

    /// Call after the gateway has stopped: finishes every request and ledger
    /// write, then closes the store.
    pub async fn close(self) {
        let Self {
            messages,
            chat,
            responses,
            openai_mock,
            jobs,
            content,
            store,
            cleanup,
            clock: _,
            mock,
            controls: _,
            playground,
            examples,
            scheduler,
            project: _,
            ledger,
        } = self;
        // Accepted calls get the grace period; what is left is cancelled.
        scheduler.shutdown().await;
        // Workers first: their ledger and job writes need the store.
        jobs.stop().await;
        messages.drain().await;
        for route in chat.iter().chain(&responses) {
            route.drain().await;
        }
        drop(openai_mock);
        playground.drain().await;
        drop((mock, examples));
        if let Some(cleanup) = cleanup {
            cleanup.abort();
            let _ = cleanup.await;
        }
        drop((messages, chat, responses, playground, jobs, content, ledger));
        if let Some(store) = store.and_then(Arc::into_inner) {
            store.close().await;
        }
    }
}
