//! Exercise the loopback tool server using the provider's HTTP transport.
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::{LinkedChatServer, testing::Run};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use uuid::Uuid;

pub struct Setup {
    pub scheduler: Arc<SchedulerService>,
    pub db: Arc<SqliteChatStore>,
    pub queue: QueueCoordinator,
    pub approvals: Arc<AppApprovals>,
    pub runs: mpsc::UnboundedReceiver<Run>,
    pub started: mpsc::UnboundedReceiver<LinkedChatEvent>,
    pub chats: Arc<ChatService>,
    pub watched: WatchedQueue,
    pub running: std::collections::HashSet<Uuid>,
    pub temp: Arc<tempfile::TempDir>,
}

pub async fn setup(scheduled: bool, linked: bool) -> Setup {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    open_app(Arc::new(temp), scheduled, linked).await
}

/// The app over an existing database, as after a launch.
pub async fn open_app(temp: Arc<tempfile::TempDir>, scheduled: bool, linked: bool) -> Setup {
    let path = temp.path().join("chats.sqlite3");
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    db.save_app_settings(&AppSettings {
        scheduled_tasks_enabled: scheduled,
        linked_chats_enabled: linked,
        ..Default::default()
    })
    .await
    .unwrap();
    let (service, runs) = crate::support::conversation(&db, temp.path());
    let server = LinkedChatServer::new();
    let approvals = Arc::new(AppApprovals::default());
    let conversation = Arc::new(
        service
            .with_instructions(
                Arc::new(InstructionService::new(db.clone(), db.clone(), db.clone())),
                db.clone(),
            )
            .with_linked_chats(Arc::new(server.clone()))
            .with_app_approvals(approvals.clone()),
    );
    let (queue, coordinator_events) = crate::support::queue(&db, conversation.clone());
    let (linked_output, started) = mpsc::unbounded_channel();
    let linked = Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: db.clone(),
            workspace: db.clone(),
            settings: db.clone(),
            queue_queries: db.clone(),
            store: db.clone(),
            conversation: conversation.clone(),
            queue: queue.clone(),
            approvals: approvals.clone(),
        },
        linked_output,
    ));
    server.attach(linked.clone());
    let chats = Arc::new(ChatService::new(db.clone(), db.clone()).with_setup_writes(db.clone()));
    let scheduler = Arc::new(SchedulerService::new(
        SchedulerPorts {
            store: db.clone(),
            settings: db.clone(),
            workspace: db.clone(),
            chats: chats.clone(),
            queue: queue.clone(),
            clock: Arc::new(SystemClock),
            launch_folder: temp.path().into(),
        },
        mpsc::unbounded_channel().0,
    ));
    let watched = watch_queue(coordinator_events, linked, scheduler.clone());
    server.attach_schedules(Arc::new(ScheduleToolService::new(ScheduleToolPorts {
        scheduler: scheduler.clone(),
        settings: db.clone(),
        workspace: db.clone(),
        chats: db.clone(),
        conversation,
        approvals: approvals.clone(),
    })));
    Setup {
        chats,
        scheduler,
        db,
        queue,
        approvals,
        runs,
        started,
        watched,
        running: Default::default(),
        temp,
    }
}

impl Setup {
    pub async fn next_event(&mut self, expected: &str) -> QueueEvent {
        let event = tokio::time::timeout(Duration::from_secs(5), self.watched.events.recv())
            .await
            .expect(expected)
            .unwrap();
        self.track(&event);
        event
    }

    pub fn track(&mut self, event: &QueueEvent) {
        match event {
            QueueEvent::Started(chat) => {
                self.running.insert(*chat);
            }
            QueueEvent::Finished(chat, _) => {
                self.running.remove(chat);
            }
            _ => {}
        }
    }

    pub async fn send(&self, chat: Uuid, text: &str) {
        self.queue
            .enqueue(EnqueueInput {
                chat_id: chat,
                draft: Draft {
                    text: text.into(),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
    }
    pub async fn next_run(&mut self) -> Run {
        tokio::time::timeout(Duration::from_secs(5), self.runs.recv())
            .await
            .expect("a turn should start")
            .unwrap()
    }
}

pub async fn call_at(
    endpoint: &LinkedChatsEndpoint,
    tool: &str,
    arguments: Value,
) -> (String, bool) {
    let (status, reply) = post(
        endpoint,
        Some(&endpoint.token),
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
        &[],
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let result = &reply["result"];
    (
        result["content"][0]["text"].as_str().unwrap().to_owned(),
        result["isError"].as_bool().unwrap(),
    )
}

pub async fn instructions(run: &Run) -> Option<String> {
    let endpoint = run.request.linked_chats.as_ref().unwrap();
    let (_, reply) = post(
        endpoint,
        Some(&endpoint.token),
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        &[],
    )
    .await;
    reply["result"]["instructions"].as_str().map(str::to_owned)
}

pub async fn tool_names(run: &Run) -> Vec<String> {
    let endpoint = run.request.linked_chats.as_ref().unwrap();
    let (_, reply) = post(
        endpoint,
        Some(&endpoint.token),
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        &[],
    )
    .await;
    reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// A plain HTTP/1.1 POST, as the providers' MCP clients send it.
pub async fn post(
    endpoint: &LinkedChatsEndpoint,
    token: Option<&str>,
    body: &Value,
    extra: &[(&str, &str)],
) -> (u16, Value) {
    request(endpoint, "POST", token, Some(body), extra).await
}

pub async fn request(
    endpoint: &LinkedChatsEndpoint,
    method: &str,
    token: Option<&str>,
    body: Option<&Value>,
    extra: &[(&str, &str)],
) -> (u16, Value) {
    let address = endpoint
        .url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut head = format!(
        "{method} /mcp HTTP/1.1\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if !extra.iter().any(|(key, _)| *key == "Host") {
        head.push_str(&format!("Host: {address}\r\n"));
    }
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    for (key, value) in extra {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let status = response[9..12].parse().unwrap();
    let body = response.split_once("\r\n\r\n").unwrap().1;
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}
