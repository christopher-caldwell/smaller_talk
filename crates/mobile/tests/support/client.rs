//! A minimal HTTPS client, so each test controls exactly when bytes are read.
use serde_json::Value;
use std::{net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};

#[derive(Clone)]
pub struct Client {
    pub authority: String,
    pub address: SocketAddr,
    tls: TlsConnector,
    pub cookies: Vec<(String, String)>,
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

async fn head(
    stream: &mut BufReader<TlsStream<TcpStream>>,
) -> Option<(u16, Vec<(String, String)>)> {
    let mut line = String::new();
    stream.read_line(&mut line).await.ok()?;
    let status = line.split(' ').nth(1)?.parse().ok()?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        stream.read_line(&mut line).await.ok()?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            return Some((status, headers));
        };
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
}

pub struct Events(BufReader<TlsStream<TcpStream>>);

impl Events {
    /// The next event, or `None` once the Mac has closed the connection.
    pub async fn next(&mut self) -> Option<(String, Value)> {
        let mut name = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            if self.0.read_line(&mut line).await.ok()? == 0 {
                return None;
            }
            if let Some(event) = line.trim_end().strip_prefix("event: ") {
                name = event.into();
            } else if let Some(data) = line.trim_end().strip_prefix("data: ") {
                return Some((name, serde_json::from_str(data).unwrap()));
            }
        }
    }
}

impl Client {
    pub fn new(url: &str, certificate: &str) -> Self {
        let authority = url.strip_prefix("https://").unwrap().to_owned();
        let port: u16 = authority.rsplit(':').next().unwrap().parse().unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap())
            .unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        Self {
            authority,
            address: SocketAddr::from(([127, 0, 0, 1], port)),
            tls: TlsConnector::from(Arc::new(config)),
            cookies: Vec::new(),
        }
    }

    async fn open(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Option<BufReader<TlsStream<TcpStream>>> {
        let tcp = TcpStream::connect(self.address).await.ok()?;
        let name = ServerName::try_from("localhost").unwrap();
        let mut stream = self.tls.connect(name, tcp).await.ok()?;
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        let has = |name: &str| headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
        if !has("host") {
            request += &format!("Host: {}\r\n", self.authority);
        }
        if method == "POST" && !has("origin") {
            request += &format!("Origin: https://{}\r\n", self.authority);
        }
        if method == "POST" {
            request += &format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            );
        }
        if !self.cookies.is_empty() {
            let cookies = self
                .cookies
                .iter()
                .map(|(n, v)| format!("{n}={v}"))
                .collect::<Vec<_>>();
            request += &format!("Cookie: {}\r\n", cookies.join("; "));
        }
        for (name, value) in headers.iter().filter(|(_, v)| !v.is_empty()) {
            request += &format!("{name}: {value}\r\n");
        }
        request += "Connection: close\r\n\r\n";
        stream.write_all(request.as_bytes()).await.ok()?;
        stream.write_all(body).await.ok()?;
        Some(BufReader::new(stream))
    }

    pub async fn request(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Reply {
        self.request_bytes(method, path, headers, body.as_bytes())
            .await
    }

    pub async fn request_bytes(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Reply {
        let mut stream = self.open(method, path, headers, body).await.unwrap();
        let (status, headers) = head(&mut stream).await.unwrap();
        let mut body = Vec::new();
        let _ = stream.read_to_end(&mut body).await;
        for (name, value) in &headers {
            if name == "set-cookie" {
                let (name, value) = value.split(';').next().unwrap().split_once('=').unwrap();
                self.cookies.retain(|(n, _)| n != name);
                self.cookies.push((name.into(), value.into()));
            }
        }
        Reply {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    pub async fn get(&mut self, path: &str) -> Reply {
        self.request("GET", path, &[], "").await
    }

    #[allow(dead_code)]
    pub async fn stream_cookie(&self) -> Option<String> {
        let mut stream = self.open("GET", "/api/stream", &[], b"").await.unwrap();
        let (status, headers) = head(&mut stream).await.unwrap();
        assert_eq!(status, 200);
        headers
            .into_iter()
            .find(|(key, _)| key == "set-cookie")
            .map(|(_, v)| v)
    }

    pub async fn stream(&self, path: &str) -> Result<Events, u16> {
        let mut stream = self.open("GET", path, &[], b"").await.ok_or(0u16)?;
        let (status, _) = head(&mut stream).await.ok_or(0u16)?;
        if status == 200 {
            Ok(Events(stream))
        } else {
            Err(status)
        }
    }
}
