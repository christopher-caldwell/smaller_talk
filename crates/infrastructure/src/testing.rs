//! Local adapters driven by integration tests.
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use smaller_talk_application::*;
use smaller_talk_domain::*;
use std::{sync::Mutex, time::Duration};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub struct Run {
    pub controls: mpsc::UnboundedReceiver<SteerCommand>,
    pub responses: mpsc::UnboundedReceiver<InteractionResponse>,
    pub request: ExecutionRequest,
    pub events: mpsc::UnboundedSender<ExecutionEvent>,
    pub finish: oneshot::Sender<Result<(), String>>,
}

impl Run {
    pub fn chat(&self) -> Uuid {
        self.request.chat_id
    }
    /// End the turn with a final answer.
    pub fn answer(self, text: &str) {
        self.events
            .send(ExecutionEvent::TextDelta(text.into()))
            .unwrap();
        self.events
            .send(ExecutionEvent::FinalAnswerText(text.into()))
            .unwrap();
        self.finish.send(Ok(())).unwrap();
    }
}

pub struct Agent(pub mpsc::UnboundedSender<Run>);

#[async_trait]
impl ExecutionAdapter for Agent {
    async fn usage(&self, provider: Provider) -> Result<ProviderUsage, ExecutionError> {
        Ok(ProviderUsage::Report(format!(
            "{} usage fixture",
            provider.label()
        )))
    }

    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        Ok(ProviderCapabilities {
            provider,
            models: vec![
                ModelCapability {
                    id: "test-model".into(),
                    label: "Test".into(),
                    efforts: vec!["low".into(), "high".into()],
                    efforts_known: true,
                    default_effort: Some("low".into()),
                    images: true,
                    is_default: true,
                },
                ModelCapability {
                    id: "other-model".into(),
                    label: "Other".into(),
                    efforts: vec!["medium".into()],
                    efforts_known: true,
                    default_effort: Some("medium".into()),
                    images: true,
                    is_default: false,
                },
            ],
        })
    }
    async fn execute(
        &self,
        _: ExecutionRequest,
        _: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        unreachable!()
    }
    async fn execute_controlled(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        responses: mpsc::UnboundedReceiver<InteractionResponse>,
        controls: mpsc::UnboundedReceiver<SteerCommand>,
    ) -> Result<(), ExecutionError> {
        let (finish, receiver) = oneshot::channel();
        self.0
            .send(Run {
                request,
                events,
                finish,
                controls,
                responses,
            })
            .unwrap_or_else(|_| panic!("test stopped"));
        receiver
            .await
            .unwrap_or(Err("dropped".into()))
            .map_err(ExecutionError::new)
    }
}

/// Play one event script per request. A "fail" prompt disconnects after its last event.
pub struct Scripted(pub fn(&ExecutionRequest) -> Vec<ExecutionEvent>);

#[async_trait]
impl ExecutionAdapter for Scripted {
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        for event in (self.0)(&request) {
            events.send(event).unwrap();
        }
        if request.prompt.starts_with("fail") {
            return Err(ExecutionError::new("Provider disconnected"));
        }
        Ok(())
    }
}

/// Wall-clock time that moves only when the test says. A sleep reports how long it was asked
/// for and returns when the test resumes it.
pub struct ManualClock {
    pub now: Mutex<DateTime<Utc>>,
    pub sleeps: mpsc::UnboundedSender<Duration>,
    pub resume: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
}

#[async_trait]
impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
    async fn sleep(&self, duration: Duration) {
        let _ = self.sleeps.send(duration);
        self.resume.lock().await.recv().await;
    }
    fn next_due(&self, cadence: &Cadence, after: DateTime<Utc>) -> DateTime<Utc> {
        cadence.next_due(after, &Utc)
    }
    fn stamp(&self, at: DateTime<Utc>) -> String {
        at.format("%b %-d, %H:%M").to_string()
    }
}

pub struct TestSkills(pub std::sync::atomic::AtomicBool);
#[async_trait]
impl SkillCatalog for TestSkills {
    fn revision(&self, _: Provider) -> u64 {
        0
    }
    async fn discover(
        &self,
        provider: Provider,
        workspace: &std::path::Path,
    ) -> Result<Vec<SkillDescriptor>, ExecutionError> {
        Ok(["review", "correct"]
            .into_iter()
            .map(|name| SkillDescriptor {
                reference: SkillReference {
                    provider,
                    name: name.into(),
                    path: workspace.join(name).join("SKILL.md"),
                    workspace: workspace.into(),
                },
                description: name.into(),
                source: "Project".into(),
                command: name.into(),
                unavailable: (!self.0.load(std::sync::atomic::Ordering::SeqCst))
                    .then(|| "Skill is disabled".into()),
            })
            .collect())
    }
    async fn inspect(&self, _: &SkillReference) -> Result<String, ExecutionError> {
        unreachable!()
    }
}
