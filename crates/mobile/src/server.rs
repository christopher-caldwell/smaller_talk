//! TLS listener with bounds on handshakes, connections and writes.
use crate::{
    access::Access,
    controller::{Config, StartError},
    routes,
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use smaller_talk_application::{MonitorService, RemoteControl};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::{JoinHandle, JoinSet},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};
use uuid::Uuid;

const MAX_CONNECTIONS: usize = 48;
const MAX_CONNECTIONS_PER_PEER: usize = 12;
/// Handshakes are bounded apart from the streams that stay open after them.
const MAX_HANDSHAKES: usize = 8;
const HANDSHAKE: Duration = Duration::from_secs(5);
const HEADERS: Duration = Duration::from_secs(10);
/// A reader that accepts nothing for this long is disconnected and starts over.
pub(crate) const WRITE: Duration = Duration::from_secs(10);

/// The device a connection has authenticated as, so revocation can close it.
#[derive(Clone, Default)]
pub(crate) struct Peer {
    pub address: Option<IpAddr>,
    pub device: Arc<Mutex<Option<Uuid>>>,
}

impl Peer {
    pub(crate) fn device(&self) -> Option<Uuid> {
        *self
            .device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn authenticate(&self, device: Uuid) {
        *self
            .device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(device);
    }
}

pub(crate) struct Server {
    url: String,
    shutdown: watch::Sender<bool>,
    lost: Arc<Mutex<Option<String>>>,
    task: JoinHandle<()>,
}

/// The netmask of `address` while some interface still has it.
fn netmask(address: IpAddr) -> Option<IpAddr> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|i| i.ip() == address)
        .map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => v4.netmask.into(),
            if_addrs::IfAddr::V6(v6) => v6.netmask.into(),
        })
}

fn same_network(local: IpAddr, mask: IpAddr, peer: IpAddr) -> bool {
    match (local, mask, peer) {
        (IpAddr::V4(l), IpAddr::V4(m), IpAddr::V4(p)) => {
            u32::from(l) & u32::from(m) == u32::from(p) & u32::from(m)
        }
        (IpAddr::V6(l), IpAddr::V6(m), IpAddr::V6(p)) => {
            u128::from(l) & u128::from(m) == u128::from(p) & u128::from(m)
        }
        _ => false,
    }
}

fn tls(config: &Config) -> Result<TlsAcceptor, StartError> {
    let certificates = CertificateDer::pem_file_iter(&config.certificate)
        .and_then(|certificates| certificates.collect::<Result<Vec<_>, _>>())
        .map_err(|_| StartError::Certificate)?;
    let key = PrivateKeyDer::from_pem_file(&config.key).map_err(|_| StartError::Certificate)?;
    let mut server = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| StartError::Certificate)?
    .with_no_client_auth()
    .with_single_cert(certificates, key)
    .map_err(|_| StartError::Certificate)?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server)))
}

impl Server {
    pub(crate) async fn start(
        config: Config,
        access: Arc<Access>,
        monitor: Arc<MonitorService>,
        control: Option<(Arc<RemoteControl>, std::path::PathBuf)>,
    ) -> Result<Self, StartError> {
        let acceptor = tls(&config)?;
        let mask = netmask(config.address).ok_or(StartError::Address(config.address))?;
        let requested = SocketAddr::new(config.address, config.port);
        let listener = TcpListener::bind(requested)
            .await
            .map_err(|e| StartError::Bind(requested, e))?;
        let port = listener
            .local_addr()
            .map_err(|e| StartError::Bind(requested, e))?
            .port();
        let authority = if port == 443 {
            config.hostname.to_ascii_lowercase()
        } else {
            format!("{}:{port}", config.hostname.to_ascii_lowercase())
        };
        let url = format!("https://{authority}");
        let (shutdown, stopping) = watch::channel(false);
        let router = routes::router(
            authority,
            config.port,
            access.clone(),
            monitor,
            stopping.clone(),
            control,
        );
        let lost = Arc::new(Mutex::new(None));
        let task = tokio::spawn(accept(Accept {
            listener,
            acceptor,
            router,
            access,
            stopping,
            address: config.address,
            mask,
            renewal: config.managed.then_some(config),
            lost: lost.clone(),
        }));
        Ok(Self {
            url,
            shutdown,
            lost,
            task,
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn problem(&self) -> Option<String> {
        self.lost
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
    }
}

struct Accept {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    router: axum::Router,
    access: Arc<Access>,
    stopping: watch::Receiver<bool>,
    address: IpAddr,
    mask: IpAddr,
    renewal: Option<Config>,
    lost: Arc<Mutex<Option<String>>>,
}

async fn accept(mut server: Accept) {
    let mut connections = JoinSet::new();
    let mut peers = HashMap::<tokio::task::Id, IpAddr>::new();
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    // A Mac can keep the same listener open across the leaf renewal window.
    let mut renewal = tokio::time::interval(Duration::from_secs(86400));
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    renewal.tick().await;
    let mut network = tokio::time::interval(Duration::from_secs(5));
    loop {
        let accepted = tokio::select! {
            _ = server.stopping.changed() => break,
            _ = renewal.tick(), if server.renewal.is_some() => {
                let Some(config) = server.renewal.clone() else { continue };
                let updated = tokio::task::spawn_blocking(move || {
                    let dir = config.certificate.parent().ok_or(StartError::Config)?;
                    crate::setup::issue(dir, &config.hostname)?;
                    tls(&config)
                }).await;
                match updated {
                    Ok(Ok(acceptor)) => server.acceptor = acceptor,
                    _ => {
                        *server.lost.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(StartError::Setup.to_string());
                        break;
                    }
                }
                continue;
            }
            _ = network.tick() => {
                if netmask(server.address) == Some(server.mask) {
                    continue;
                }
                *server.lost.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
                    "The network changed, so mobile access stopped. Turn it off and on to use this network."
                        .into(),
                );
                break;
            }
            Some(done) = connections.join_next_with_id() => {
                let id = match &done { Ok((id, ())) => *id, Err(e) => e.id() };
                peers.remove(&id);
                continue;
            }
            accepted = server.listener.accept() => accepted,
        };
        let Ok((stream, peer)) = accepted else {
            // Such as too many open files; do not spin.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let ip = peer.ip();
        if !same_network(server.address, server.mask, ip)
            || connections.len() >= MAX_CONNECTIONS
            || peers.values().filter(|p| **p == ip).count() >= MAX_CONNECTIONS_PER_PEER
        {
            continue;
        }
        let Ok(handshake) = handshakes.clone().try_acquire_owned() else {
            continue;
        };
        let handle = connections.spawn(connection(
            stream,
            handshake,
            ip,
            server.acceptor.clone(),
            server.router.clone(),
            server.access.clone(),
        ));
        peers.insert(handle.id(), ip);
    }
    // Dropping the set closes every socket, whatever it was writing.
    connections.shutdown().await;
}

async fn connection(
    stream: TcpStream,
    handshake: OwnedSemaphorePermit,
    ip: IpAddr,
    acceptor: TlsAcceptor,
    router: axum::Router,
    access: Arc<Access>,
) {
    let _ = stream.set_nodelay(true);
    let stream = WriteDeadline {
        stream,
        stalled: None,
    };
    let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await else {
        return;
    };
    drop(handshake);
    let peer = Peer {
        address: Some(ip),
        device: Default::default(),
    };
    let mut changes = access.subscribe();
    let service = TowerToHyperService::new(router.layer(axum::Extension(peer.clone())));
    let serving = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADERS)
        .max_buf_size(16 * 1024)
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(serving);
    let mut expiry = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = &mut serving => return,
            _ = changes.changed() => {}
            _ = expiry.tick() => {}
        }
        if peer.device().is_some_and(|id| !access.is_valid(id)) {
            return;
        }
    }
}

/// Fails a write that makes no progress, so a stalled reader cannot hold a connection.
struct WriteDeadline {
    stream: TcpStream,
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl WriteDeadline {
    fn bound<T>(&mut self, cx: &mut Context<'_>, poll: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if poll.is_ready() {
            self.stalled = None;
            return poll;
        }
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WRITE)));
        match stalled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for WriteDeadline {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for WriteDeadline {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.bound(cx, poll)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.stream).poll_flush(cx);
        self.bound(cx, poll)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.stream).poll_shutdown(cx);
        self.bound(cx, poll)
    }
}
