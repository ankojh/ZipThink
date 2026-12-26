use std::sync::Arc;

use zipthink_core::{
    BoxFuture, Clock, DeliveryState, ErrorCode, NativeEnvelope, Protocol, Provider, ProviderChunks,
    ProviderReply, RunError, RunRequest, Stage, TraceId, Upstream, UpstreamRequestId,
};

use crate::script::{Broken, Exchange, Head, Script};

/// The route a protocol is dispatched to.
pub fn protocol_path(protocol: Protocol) -> Option<&'static str> {
    match protocol {
        Protocol::AnthropicMessages => Some("/v1/messages"),
        Protocol::OpenaiChatCompletions => Some("/v1/chat/completions"),
        Protocol::OpenaiResponses => Some("/v1/responses"),
        _ => None,
    }
}

/// The in-process mock. [`Provider::send`] buffers the response;
/// [`Provider::open`] gives it in the scripted chunks.
#[derive(Clone)]
pub struct MockProvider {
    script: Arc<Script>,
    clock: Arc<dyn Clock>,
}

impl MockProvider {
    pub fn new(script: Arc<Script>, clock: Arc<dyn Clock>) -> Self {
        Self { script, clock }
    }

    async fn start(&self, request: &RunRequest) -> Result<(Exchange, Head), RunError> {
        let trace = request.trace_id().clone();
        let protocol = request.native().protocol();
        let path = protocol_path(protocol).ok_or_else(|| {
            RunError::new(ErrorCode::Unsupported, trace.clone()).with_stage(Stage::Dispatch)
        })?;
        let mut exchange = self
            .script
            .dispatch(self.clock.clone(), "POST", path, request.native().bytes())
            .map_err(|e| {
                let place = match &e.step {
                    Some(step) => format!("{}.{step}", e.case),
                    None => e.case.clone(),
                };
                RunError::new(ErrorCode::Conflict, trace.clone())
                    .with_stage(Stage::Dispatch)
                    .with_field(place, e.kind.as_str())
            })?;
        let head = exchange.head().await.map_err(|e| broken(e, &trace))?;
        Ok((exchange, head))
    }

    async fn exchange(&self, request: RunRequest) -> Result<NativeEnvelope, RunError> {
        let trace = request.trace_id().clone();
        let protocol = request.native().protocol();
        let (mut exchange, head) = self.start(&request).await?;
        let mut body = Vec::new();
        while let Some(chunk) = exchange.next_chunk().await.map_err(|e| broken(e, &trace))? {
            body.extend(chunk);
        }
        let request_id = UpstreamRequestId::new(head.request_id).ok();
        let response = NativeEnvelope::parse(protocol, body.clone())
            .unwrap_or_else(|_| NativeEnvelope::opaque(protocol, body))
            .with_upstream(Upstream {
                status: head.status,
                request_id: request_id.clone(),
            });
        if (200..300).contains(&head.status) {
            Ok(response)
        } else {
            Err(RunError::upstream(trace, head.status, request_id).with_upstream_body(response))
        }
    }
}

fn broken(broken: Broken, trace: &TraceId) -> RunError {
    let trace = trace.clone();
    match broken {
        Broken::Lost => RunError::new(ErrorCode::Transport, trace),
        Broken::Disconnected => RunError::new(ErrorCode::Transport, trace)
            .with_stage(Stage::Upstream)
            .with_delivery(DeliveryState::Incomplete),
        Broken::Clock => RunError::new(ErrorCode::Internal, trace),
    }
}

impl Provider for MockProvider {
    fn send(&self, request: RunRequest) -> BoxFuture<'_, Result<NativeEnvelope, RunError>> {
        Box::pin(self.exchange(request))
    }

    fn open(&self, request: RunRequest) -> BoxFuture<'_, Result<ProviderReply, RunError>> {
        Box::pin(async move {
            let (exchange, head) = self.start(&request).await?;
            Ok(ProviderReply {
                status: head.status,
                request_id: UpstreamRequestId::new(head.request_id).ok(),
                chunks: Box::new(Scripted {
                    exchange,
                    trace: request.trace_id().clone(),
                }),
            })
        })
    }
}

struct Scripted {
    exchange: Exchange,
    trace: TraceId,
}

impl ProviderChunks for Scripted {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, RunError>> {
        Box::pin(async move {
            let chunk = self.exchange.next_chunk().await;
            chunk.map_err(|e| broken(e, &self.trace))
        })
    }
}
