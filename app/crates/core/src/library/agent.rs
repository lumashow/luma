use std::future::Future;
use std::sync::Arc;

use futures_util::stream::{self, BoxStream, StreamExt};
use luma_lib::agent::AgentService;
use luma_lib::agent::engine::providers::Provider;
use luma_lib::agent::model::{ModelClient, ModelError, ModelEvent, ModelRequest};

use super::Library;

impl Library {
    /// A turn outlives the call that starts it, so it cannot borrow this
    /// `Library`; [`AgentService`] owns a shared handle on the same services
    /// every command runs on, which is what keeps the agent's
    /// writes and the app's reads inside one transaction boundary.
    /// The chat crate builds its `Agent` from these; core cannot name that type.
    pub fn agent_service(&self) -> (AgentService, tokio::runtime::Handle) {
        let mut service = AgentService::new(self.services.clone());
        if !self.cloud {
            // A stand-in model also refuses every CLI engine's turn, so no
            // turn reaches a model on the owner's accounts.
            service = service.with_model(Arc::new(Offline));
        }
        (service, self.runtime().handle().clone())
    }

    /// Each request a chat hands to another place's chat: the window shows
    /// the place and that chat takes the request.
    pub fn agent_handoffs(&self) -> tokio::sync::broadcast::Receiver<luma_lib::events::Handoff> {
        self.handoffs.subscribe()
    }

    /// Each problem report a chat drafted: the window shows it, and only the
    /// person sends it.
    pub fn problem_drafts(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.problem_drafts.subscribe()
    }

    /// The agent CLIs: version, account, plan usage. Reading one starts its
    /// CLI, which reads someone's account over the network, so with the cloud
    /// off nothing is read and the answer is `None`.
    pub fn agent_providers(&self) -> impl Future<Output = Option<Vec<Provider>>> + use<> {
        let service = self.cloud.then(|| self.agent_service().0);
        async move {
            match service {
                Some(service) => Some(service.providers().await),
                None => None,
            }
        }
    }
}

struct Offline;

impl ModelClient for Offline {
    fn stream(&self, _: ModelRequest) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        stream::once(async {
            Err(ModelError::Transport {
                provider: "the model provider",
                detail: "this library is offline".to_owned(),
            })
        })
        .boxed()
    }
}
