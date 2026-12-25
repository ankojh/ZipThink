//! One authenticated, budgeted route. Only the mock control bypasses this.
use std::{path::Path, sync::Arc};
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{InstallationConfig, Limit, LimitScope, builtin_registry};
use zipthink_providers::{SecretLookup, Transport};
use zipthink_runtime::{Class, Coordinator, Limits, Scheduler};
use zipthink_server::{
    Authenticator, CHAT_PATH, Gateway, MESSAGES_PATH, Messages, MessagesParts, RESPONSES_PATH,
    Shutdown, SystemClock, bind, chat_routes, messages_routes, responses_routes,
};
use zipthink_store::{Persistence, resolve};

pub struct Route {
    pub addr: String,
    pub bearer: String,
    shutdown: Shutdown,
    task: tokio::task::JoinHandle<()>,
    messages: Arc<Messages>,
}

impl Route {
    pub async fn open(
        path: &str,
        config: InstallationConfig,
        data: &Path,
        prices: &str,
        price_connection: &str,
        secrets: SecretLookup,
    ) -> Self {
        let clock = Arc::new(SystemClock::default());
        let policy = config.effective_policy().policy().clone();
        let Persistence::Metadata(store, _) =
            resolve(&policy, data, None, clock.clone()).await.unwrap()
        else {
            panic!("metadata required")
        };
        let project = config.project.clone();
        let ledger = Ledger::open(store.clone(), clock.clone()).await.unwrap();
        ledger
            .set_limit(
                project.clone(),
                LimitScope::Project,
                Limit::Cap(config.project_spend_limit),
            )
            .await
            .unwrap();
        let connection = config.connection("target").unwrap();
        let parts = MessagesParts {
            coordinator: Coordinator::new(clock.clone(), Some(ledger)).with_scheduler(
                Scheduler::new(
                    clock.clone(),
                    Limits {
                        global: 1,
                        ..Limits::default()
                    },
                ),
                Class::Live,
            ),
            store: store.clone(),
            capture: None,
            transport: Some(Transport::new(connection, secrets).unwrap()),
            provider: connection.provider.as_str().into(),
            prices: RateSheet::parse(prices).unwrap(),
            price_connection: price_connection.into(),
            policy,
            registry: builtin_registry().unwrap(),
            sink: None,
            clock: clock.clone(),
        };
        let (messages, router) = match path {
            MESSAGES_PATH => {
                let m = Messages::new(parts);
                (m.clone(), messages_routes(m))
            }
            CHAT_PATH => {
                let m = Messages::chat_completions(parts, None);
                (m.clone(), chat_routes(Some(m)))
            }
            RESPONSES_PATH => {
                let m = Messages::responses(parts, None, connection, Some(store));
                (m.clone(), responses_routes(Some(m)))
            }
            _ => unreachable!(),
        };
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let key = format!("{:032x}", u128::from_le_bytes(random));
        let auth = Authenticator::new(project, clock)
            .with_project_key(&key)
            .unwrap();
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.addr().to_string();
        let gateway = Gateway::new(Arc::new(auth)).native_routes(router);
        let shutdown = Shutdown::new();
        let task = tokio::spawn(gateway.serve(listener, shutdown.clone()));
        Self {
            addr,
            bearer: format!("Bearer {key}"),
            shutdown,
            task,
            messages,
        }
    }

    pub async fn close(self) {
        self.shutdown.trigger();
        self.task.await.unwrap();
        self.messages.drain().await;
    }
}
