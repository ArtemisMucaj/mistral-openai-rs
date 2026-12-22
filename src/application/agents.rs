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

    /// Without a model name, the last agent that can be used answers with its
    /// default model. If there is none, the last agent's error counts.
    async fn start_any(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        let mut first_error = None;
        for agent in self.agents.iter().rev() {
            match agent.start(conversation).await {
                Err(
                    error @ (RelayError::SignedOut(_)
                    | RelayError::AgentUnavailable { .. }
                    | RelayError::AgentExited
                    | RelayError::Agent(_)),
                ) => {
                    first_error.get_or_insert(error);
                }
                outcome => return outcome,
            }
        }
        Err(first_error.unwrap_or_else(|| unknown("default")))
    }
}

fn unknown(model: &str) -> RelayError {
    RelayError::UnknownModel(format!("no such model: {model}"))
}

fn log(error: &RelayError) {
    match error {
        // Nobody needs every agent.
        RelayError::AgentUnavailable { .. } => tracing::info!("models left out: {error}"),
        _ => tracing::warn!("models left out: {error}"),
    }
}

#[async_trait]
impl Agent for Agents {
    async fn start(&self, conversation: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
        let Some(model) = conversation.model.as_deref() else {
            return self.start_any(conversation).await;
        };
        let agent = self.agents.iter().find(|agent| agent.serves(model));
        agent
            .ok_or_else(|| unknown(model))?
            .start(conversation)
            .await
    }

    /// The models of every agent that works. Fails only if none does.
    async fn models(&self) -> Result<Vec<Model>, RelayError> {
        let answers = join_all(self.agents.iter().map(|agent| agent.models())).await;
        let mut models = Vec::new();
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        for (answer, last) in answers.into_iter().zip(failures.iter_mut()) {
            match answer {
                Ok(offered) => {
                    models.extend(offered);
                    *last = None;
                }
                Err(error) => {
                    if last.as_ref() != Some(&error) {
                        log(&error);
                    }
                    *last = Some(error);
                }
            }
        }
        if failures.iter().any(Option::is_none) {
            return Ok(models);
        }
        // The failure that is easiest to do something about.
        let first = failures.iter().flatten().min_by_key(|error| match error {
            RelayError::SignedOut(_) => 0,
            RelayError::AgentUnavailable { .. } => 2,
            _ => 1,
        });
        first.cloned().map_or(Ok(models), Err)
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
        /// What it fails with, or `None` if it works.
        broken: Option<RelayError>,
    }

    #[async_trait]
    impl Agent for Named {
        async fn start(&self, _: &Conversation) -> Result<Box<dyn Turn>, RelayError> {
            Err(self
                .broken
                .clone()
                .unwrap_or_else(|| RelayError::InvalidRequest(self.prefix.into())))
        }

        async fn models(&self) -> Result<Vec<Model>, RelayError> {
            if let Some(error) = &self.broken {
                return Err(error.clone());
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
        let broken = |works: bool, name| (!works).then(|| signed_out(name));
        failing(broken(first_works, "a"), broken(last_works, "b"))
    }

    fn failing(first: Option<RelayError>, last: Option<RelayError>) -> Agents {
        let agent = |prefix, broken| -> Box<dyn Agent> { Box::new(Named { prefix, broken }) };
        Agents::new(vec![agent("a", first), agent("b", last)])
    }

    fn signed_out(name: &str) -> RelayError {
        RelayError::SignedOut(name.into())
    }

    fn started(name: &str) -> RelayError {
        RelayError::InvalidRequest(name.into())
    }

    fn missing() -> RelayError {
        RelayError::AgentUnavailable {
            command: "x".into(),
            reason: "not found".into(),
        }
    }

    async fn chosen(model: Option<&str>) -> RelayError {
        chosen_from(agents(true, true), model).await
    }

    async fn chosen_from(agents: Agents, model: Option<&str>) -> RelayError {
        let conversation = Conversation {
            model: model.map(str::to_owned),
            ..Conversation::default()
        };
        match agents.start(&conversation).await {
            Ok(_) => panic!("the test agents never start"),
            Err(error) => error,
        }
    }

    #[tokio::test]
    async fn the_model_name_picks_the_agent() {
        assert_eq!(chosen(Some("a-1")).await, started("a"));
        assert_eq!(chosen(Some("b-1")).await, started("b"));
        assert_eq!(chosen(None).await, started("b"));
        assert!(matches!(
            chosen(Some("c-1")).await,
            RelayError::UnknownModel(_)
        ));
    }

    #[tokio::test]
    async fn without_a_model_any_agent_that_works_will_do() {
        for broken in [signed_out("b"), missing(), RelayError::AgentExited] {
            let error = chosen_from(failing(None, Some(broken)), None).await;
            assert_eq!(error, started("a"));
        }
        let error = chosen_from(agents(false, false), None).await;
        assert_eq!(error, signed_out("b"));
        // A name is a choice, so nobody else steps in.
        let error = chosen_from(agents(true, false), Some("b-1")).await;
        assert_eq!(error, signed_out("b"));
    }

    #[tokio::test]
    async fn an_agent_that_fails_does_not_hide_the_others() {
        let ids = |models: Vec<Model>| models.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(
            ids(agents(true, true).models().await.unwrap()),
            ["a-1", "b-1"]
        );
        assert_eq!(ids(agents(true, false).models().await.unwrap()), ["a-1"]);
        assert_eq!(agents(false, false).models().await, Err(signed_out("a")));
        // An agent that is there but fails says more than one that is not.
        let both = failing(Some(missing()), Some(RelayError::AgentExited));
        assert_eq!(both.models().await, Err(RelayError::AgentExited));
    }
}
