use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_infrastructure::testing::Scripted;
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

pub async fn setup(
    script: fn(&ExecutionRequest) -> Vec<ExecutionEvent>,
) -> (
    tempfile::TempDir,
    Arc<SqliteChatStore>,
    ConversationService,
    Uuid,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("chats.sqlite3");
    let store = crate::sqlite::store(&path).await;
    let chat = ChatService::new(store.clone(), store.clone())
        .create_empty_chat()
        .await
        .unwrap();
    let service = ConversationService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(Scripted(script)),
        directory.path().into(),
    )
    .with_plans(store.clone())
    .with_delegations(store.clone());
    (directory, store, service, chat.id)
}

pub struct Turn {
    pub user: Uuid,
    pub events: Vec<ConversationEvent>,
}

pub async fn send(service: &ConversationService, chat_id: Uuid, prompt: &str) -> Turn {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let result = service
        .send_message(
            SendMessageInput {
                chat_id,
                prompt: prompt.into(),
            },
            sender,
        )
        .await;
    assert_eq!(
        result.is_err(),
        prompt.starts_with("fail"),
        "{prompt}: {result:?}"
    );
    let mut events = Vec::new();
    while let Some(event) = receiver.recv().await {
        events.push(event);
    }
    let user = events
        .iter()
        .find_map(|event| match event {
            ConversationEvent::UserMessage(message) => Some(message.id),
            _ => None,
        })
        .expect("user message");
    Turn { user, events }
}
