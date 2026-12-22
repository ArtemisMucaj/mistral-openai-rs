use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use futures_util::future::join_all;

use super::{Agent, Turn};
use crate::domain::{Conversation, Model, RelayError};

/// Several agents behind one door. Each request goes to the first agent that
/// serves its model, so an agent that takes any name belongs at the end.
pub struct Agents {
    agents: Vec<Box<dyn Agent>>,
    /// What each agent failed with last, to log a problem only once.
    failures: Mutex<Vec<Option<RelayError>>>,
}

impl Agents {
    pub fn new(agents: Vec<Box<dyn Agent>>) -> Self {
        Self {
            failures: Mutex::new(vec![None; agents.len()]),
            agents,
        }
    }

    /// Without a model name, the last agent answers with its default model.
    fn choose(&self, model: Option<&str>) -> Result<&dyn Agent, RelayError> {
        let chosen = match model {
            Some(model) => self.agents.iter().find(|agent| agent.serves(model)),
            None => self.agents.last(),
        };
        chosen.map(Box::as_ref).ok_or_else(|| {
            RelayError::UnknownModel(format!("no such model: {}", model.unwrap_or("default")))
        })
    }
}

#[async_trait]
impl Agent for Agents {
    async fn start(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        self.choose(conversation.model.as_deref())?
            .start(conversation)
            .await
    }

    /// The models of every agent that works. Fails only if none does.
    async fn models(&self) -> Result<Vec<Model>, RelayError> {
        let answers = join_all(self.agents.iter().map(|agent| agent.models())).await;
        let mut models = Vec::new();
        let mut failures = Vec::new();
        let mut known = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        for (answer, known) in answers.into_iter().zip(known.iter_mut()) {
            let failure = match answer {
                Ok(offered) => {
                    models.extend(offered);
                    None
                }
                Err(error) => Some(error),
            };
            if let Some(error) = &failure {
                if known.as_ref() != Some(error) {
                    match error {
                        // Nobody needs every agent.
                        RelayError::AgentUnavailable { .. } => {
                            tracing::info!("models left out: {error}");
                        }
                        _ => tracing::warn!("models left out: {error}"),
                    }
                }
                failures.push(error.clone());
            }
            *known = failure;
        }
        if failures.len() < self.agents.len() {
            return Ok(models);
        }
        // Being signed out is the failure that can end without a restart.
        let signed_out = |error: &RelayError| matches!(error, RelayError::SignedOut(_));
        let index = failures.iter().position(signed_out).unwrap_or(0);
        failures.into_iter().nth(index).map_or(Ok(models), Err)
    }

    fn serves(&self, model: &str) -> bool {
        self.agents.iter().any(|agent| agent.serves(model))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves names with its prefix. Starting it fails with its own prefix, to
    /// show which agent was chosen.
    struct Named {
        prefix: &'static str,
        works: bool,
    }

    #[async_trait]
    impl Agent for Named {
        async fn start(&self, _: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
            Err(RelayError::Agent(self.prefix.into()))
        }

        async fn models(&self) -> Result<Vec<Model>, RelayError> {
            if !self.works {
                return Err(RelayError::SignedOut(self.prefix.into()));
            }
            Ok(vec![Model {
                id: format!("{}-1", self.prefix),
                owner: "test",
            }])
        }

        fn serves(&self, model: &str) -> bool {
            model.starts_with(self.prefix)
        }
    }

    fn agents(first_works: bool, last_works: bool) -> Agents {
        let agent = |prefix, works| -> Box<dyn Agent> { Box::new(Named { prefix, works }) };
        Agents::new(vec![agent("a", first_works), agent("b", last_works)])
    }

    async fn chosen(model: Option<&str>) -> RelayError {
        let conversation = Conversation {
            model: model.map(str::to_owned),
            ..Conversation::default()
        };
        match agents(true, true).start(&conversation).await {
            Ok(_) => panic!("the test agents never start"),
            Err(error) => error,
        }
    }

    #[tokio::test]
    async fn the_model_name_picks_the_agent() {
        assert_eq!(chosen(Some("a-1")).await, RelayError::Agent("a".into()));
        assert_eq!(chosen(Some("b-1")).await, RelayError::Agent("b".into()));
        assert_eq!(chosen(None).await, RelayError::Agent("b".into()));
        assert!(matches!(
            chosen(Some("c-1")).await,
            RelayError::UnknownModel(_)
        ));
    }

    #[tokio::test]
    async fn an_agent_that_fails_does_not_hide_the_others() {
        let ids = |models: Vec<Model>| models.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(
            ids(agents(true, true).models().await.unwrap()),
            ["a-1", "b-1"]
        );
        assert_eq!(ids(agents(true, false).models().await.unwrap()), ["a-1"]);
        assert_eq!(
            agents(false, false).models().await,
            Err(RelayError::SignedOut("a".into()))
        );
    }
}
