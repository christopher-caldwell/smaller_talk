//! The real service over temporary SQLite, with a scripted provider. Synthetic data only.
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::{Agent, Run};
use smaller_talk_mobile::Mobile;
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub struct Host {
    pub db: Arc<SqliteChatStore>,
    pub queue: QueueCoordinator,
    pub runs: mpsc::UnboundedReceiver<Run>,
    /// What the desktop would receive, after the reader has seen it.
    pub events: mpsc::UnboundedReceiver<QueueEvent>,
    pub chats: ChatService,
    pub approvals: Arc<AppApprovals>,
    pub live: Arc<LiveMonitor>,
    pub monitor: Arc<MonitorService>,
    pub mobile: Arc<Mobile>,
    /// PEM of the throwaway certificate.
    pub certificate: String,
    pub temp: tempfile::TempDir,
}

/// Write a certificate for `hostname` and a config listening on `address`.
pub fn configure(dir: &Path, hostname: &str, address: IpAddr, port: u16) -> String {
    let issued = rcgen::generate_simple_self_signed(vec![hostname.to_owned()]).unwrap();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("cert.pem"), issued.cert.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), issued.signing_key.serialize_pem()).unwrap();
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({
            "hostname": hostname, "address": address, "port": port,
            "certificate": "cert.pem", "key": "key.pem",
        })
        .to_string(),
    )
    .unwrap();
    issued.cert.pem()
}

pub async fn host() -> Host {
    host_with(None).await
}

/// `setup` is a folder already holding `config.json`; otherwise a loopback one is made.
pub async fn host_with(setup: Option<PathBuf>) -> Host {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    let (runs_tx, runs) = mpsc::unbounded_channel();
    let approvals = Arc::new(AppApprovals::default());
    let conversation = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            Arc::new(Agent(runs_tx)),
            temp.path().into(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone())
        .with_settings(db.clone())
        .with_display(db.clone())
        .with_app_approvals(approvals.clone()),
    );
    let (output, coordinator) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        conversation,
        output,
    );
    let live = Arc::new(LiveMonitor::new(Some(approvals.clone())));
    let (events, forwarding) = live.clone().tap(coordinator);
    tokio::spawn(forwarding);
    let monitor = Arc::new(MonitorService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        Arc::new(SqliteChangeFeed::new(path.clone())),
        live.clone(),
    ));
    let (dir, certificate) = match setup {
        Some(dir) => (dir, String::new()),
        None => {
            let dir = temp.path().join("mobile");
            let certificate = configure(&dir, "localhost", [127, 0, 0, 1].into(), 0);
            (dir, certificate)
        }
    };
    let mobile = Arc::new(Mobile::new(dir, monitor.clone()));
    Host {
        chats: ChatService::new(db.clone(), db.clone()),
        db,
        queue,
        runs,
        events,
        approvals,
        live,
        monitor,
        mobile,
        certificate,
        temp,
    }
}

impl Host {
    pub async fn chat(&self) -> Uuid {
        self.chats.create_empty_chat().await.unwrap().id
    }

    /// Queue a message and wait for the scripted provider to receive the turn.
    pub async fn send(&mut self, chat: Uuid, text: &str) -> Run {
        self.enqueue(chat, text).await;
        self.runs.recv().await.unwrap()
    }

    pub async fn enqueue(&self, chat: Uuid, text: &str) {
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

    pub async fn finished(&mut self, chat: Uuid) {
        while let Some(event) = self.events.recv().await {
            if matches!(event, QueueEvent::Finished(id, _) if id == chat) {
                return;
            }
        }
        panic!("queue closed");
    }
}
