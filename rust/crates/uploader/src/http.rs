use crate::{diagnostics::python_text, Event, EventSink, Transfer, TransferError, UploadResponse};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use openpilot_http_transport::hotspot::upload::UploadAgent;
use openpilot_logging::{log_site, record::Level, Value};
use p256::pkcs8::EncodePrivateKey;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub struct SigningKey {
    algorithm: Algorithm,
    pem: Vec<u8>,
}
impl SigningKey {
    pub fn load(persist: &Path) -> io::Result<Option<Self>> {
        for (name, algorithm) in [("id_rsa", Algorithm::RS256), ("id_ecdsa", Algorithm::ES256)] {
            let path = persist.join("comma").join(name);
            let public = path.with_extension("pub");
            if path.is_file() && public.is_file() {
                let pem = fs::read_to_string(path)?.into_bytes();
                let _ = fs::read_to_string(public)?;
                return Ok(Some(Self { algorithm, pem }));
            }
        }
        Ok(None)
    }
    pub fn from_pem(algorithm: Algorithm, pem: Vec<u8>) -> Self {
        Self { algorithm, pem }
    }
    pub fn token(&self, identity: &str, seconds: u64) -> Result<String, TransferError> {
        self.token_claims(
            &json!({"identity":identity,"nbf":seconds,"iat":seconds,"exp":seconds+3600}),
        )
    }
    pub fn token_claims<T: serde::Serialize>(&self, claims: &T) -> Result<String, TransferError> {
        let key = match self.algorithm {
            Algorithm::RS256 => EncodingKey::from_rsa_pem(&self.pem),
            Algorithm::ES256 if self.pem.starts_with(b"-----BEGIN EC PRIVATE KEY-----") => {
                let pem = std::str::from_utf8(&self.pem)?;
                let key = p256::SecretKey::from_sec1_pem(pem)?;
                let pkcs8 = key.to_pkcs8_der()?;
                Ok(EncodingKey::from_ec_der(pkcs8.as_bytes()))
            }
            Algorithm::ES256 => EncodingKey::from_ec_pem(&self.pem),
            _ => {
                return Err(TransferError::Contract(
                    "unsupported upload signing algorithm",
                ))
            }
        }?;
        jsonwebtoken::encode(&Header::new(self.algorithm), claims, &key)
            .map_err(TransferError::from)
    }
}

pub struct HttpTransfer {
    pub api_host: String,
    pub dongle_id: String,
    pub key: Option<SigningKey>,
    pub version_header: PathBuf,
    pub fake_upload: bool,
    pub socket_timeout: Duration,
}
enum Body {
    File(File),
    Compressed(Cursor<Vec<u8>>),
}
impl Read for Body {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(f) => f.read(output),
            Self::Compressed(f) => f.read(output),
        }
    }
}
impl Seek for Body {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(f) => f.seek(position),
            Self::Compressed(f) => f.seek(position),
        }
    }
}
impl Body {
    fn open(path: &Path, compress: bool) -> io::Result<Self> {
        let mut file = File::open(path)?;
        if compress {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 10)?;
            io::copy(&mut file, &mut encoder)?;
            Ok(Self::Compressed(Cursor::new(encoder.finish()?)))
        } else {
            Ok(Self::File(file))
        }
    }
    fn length(&mut self) -> io::Result<u64> {
        let size = self.seek(SeekFrom::End(0))?;
        self.seek(SeekFrom::Start(0))?;
        Ok(size)
    }
}

struct Response {
    status: u16,
    body: Vec<u8>,
    length: String,
}
impl HttpTransfer {
    fn agent(&self) -> UploadAgent {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(self.socket_timeout))
            .timeout_global(None)
            .max_idle_connections(0)
            // Preserve the inherited PUT default from the repository's uv.lock.
            .user_agent("python-requests/2.34.2")
            .build();
        UploadAgent::socket_timeout(config, self.socket_timeout)
    }
    fn request(
        &self,
        mut url: url::Url,
        mut method: ureq::http::Method,
        mut headers: BTreeMap<String, String>,
        mut body: Option<&mut Body>,
    ) -> Result<Response, TransferError> {
        let agents = self.agent();
        for redirects in 0..=30 {
            let mut request = ureq::http::Request::builder()
                .method(method.clone())
                .uri(url.as_str());
            let length = if let Some(ref mut body) = body {
                let length = body.length()?.to_string();
                headers.insert("content-length".into(), length.clone());
                length
            } else {
                headers
                    .get("content-length")
                    .cloned()
                    .unwrap_or_else(|| "0".into())
            };
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            let route = agents.select(&url);
            let mut response = if let Some(ref mut body) = body {
                route
                    .agent
                    .run(request.body(ureq::SendBody::from_reader(&mut **body))?)
            } else {
                route.agent.run(request.body(())?)
            }
            .inspect_err(|_| route.failed())?;
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let mut bytes = Vec::new();
            response
                .body_mut()
                .as_reader()
                .read_to_end(&mut bytes)
                .inspect_err(|_| route.failed())?;
            if let Some(location) =
                location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            {
                if redirects == 30 {
                    return Err(TransferError::Contract("exceeded 30 redirects"));
                }
                let next = url.join(&location)?;
                let standard_upgrade = url.scheme() == "http"
                    && next.scheme() == "https"
                    && url.port_or_known_default() == Some(80)
                    && next.port_or_known_default() == Some(443);
                if url.host_str() != next.host_str()
                    || (!standard_upgrade
                        && (url.scheme() != next.scheme()
                            || url.port_or_known_default() != next.port_or_known_default()))
                {
                    headers.remove("authorization");
                }
                if status == 302
                    || status == 303
                    || (status == 301 && method == ureq::http::Method::POST)
                {
                    method = ureq::http::Method::GET;
                }
                if !matches!(status, 307 | 308) {
                    body = None;
                    headers.remove("content-length");
                    headers.remove("content-type");
                    headers.remove("transfer-encoding");
                }
                headers.remove("cookie");
                url = next;
            } else {
                return Ok(Response {
                    status,
                    body: bytes,
                    length,
                });
            }
        }
        Err(TransferError::Contract("redirect limit"))
    }
    fn do_upload(
        &self,
        key: &Path,
        path: &Path,
        events: &mut dyn EventSink,
    ) -> Result<UploadResponse, TransferError> {
        let key_text = key
            .to_str()
            .ok_or(TransferError::Contract("upload key is not UTF-8"))?;
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let token = self
            .key
            .as_ref()
            .ok_or(TransferError::Contract("uploader signing key unavailable"))?
            .token(&self.dongle_id, seconds)?;
        let version = fs::read_to_string(&self.version_header)?;
        let version = version
            .split('"')
            .nth(1)
            .ok_or(TransferError::Contract("invalid version.h"))?;
        let mut url = url::Url::parse(&format!(
            "{}/v1.4/{}/upload_url/",
            self.api_host, self.dongle_id
        ))?;
        url.query_pairs_mut().append_pair("path", key_text);
        let response = self.request(
            url,
            ureq::http::Method::GET,
            BTreeMap::from([
                ("authorization".into(), format!("JWT {token}")),
                ("user-agent".into(), format!("openpilot-{version}")),
            ]),
            None,
        )?;
        if response.status == 412 {
            return Ok(UploadResponse {
                status: 412,
                content_length: response.length,
            });
        }
        let value: Value = serde_json::from_slice(&response.body)?;
        let Value::Object(value) = value else {
            return Err(TransferError::Contract("upload URL missing"));
        };
        let url = value
            .get("url")
            .ok_or(TransferError::Contract("upload URL missing"))?;
        let headers = value
            .get("headers")
            .ok_or(TransferError::Contract("upload headers missing"))?;
        events.emit(Event::text(
            log_site!(),
            Level::Debug,
            format!(
                "upload_url v1.4 {} {}",
                python_text(url)?,
                python_text(headers)?
            ),
        ))?;
        if self.fake_upload {
            return Ok(UploadResponse {
                status: 200,
                content_length: "0".into(),
            });
        }
        let Value::Text(url) = url else {
            return Err(TransferError::Contract("upload URL is not a string"));
        };
        let Value::Object(headers) = headers else {
            return Err(TransferError::Contract("upload headers are not an object"));
        };
        let headers = headers
            .iter()
            .map(|(name, value)| {
                let Value::Text(value) = value else {
                    return Err(TransferError::Contract("upload header is not a string"));
                };
                Ok((name.to_ascii_lowercase(), value.clone()))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let compress =
            key_text.ends_with(".zst") && !path.as_os_str().as_encoded_bytes().ends_with(b".zst");
        let mut body = Body::open(path, compress)?;
        let response = self.request(
            url::Url::parse(url)?,
            ureq::http::Method::PUT,
            headers,
            Some(&mut body),
        )?;
        Ok(UploadResponse {
            status: response.status,
            content_length: response.length,
        })
    }
}
impl Transfer for HttpTransfer {
    fn upload(
        &mut self,
        key: &Path,
        path: &Path,
        events: &mut dyn EventSink,
    ) -> Result<UploadResponse, TransferError> {
        self.do_upload(key, path, events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn transfer() -> HttpTransfer {
        HttpTransfer {
            api_host: String::new(),
            dongle_id: String::new(),
            key: None,
            version_header: PathBuf::new(),
            fake_upload: false,
            socket_timeout: Duration::from_secs(3),
        }
    }

    #[test]
    fn private_cloud_endpoints_keep_socket_timeouts_without_environment_proxies() {
        let clients = transfer().agent();
        for host in [
            "localhost",
            "192.168.1.1",
            "100.85.0.1",
            "[fd7a:115c:a1e0::42]",
        ] {
            let url = url::Url::parse(&format!("https://{host}/logs")).unwrap();
            let route = clients.select(&url);
            assert!(!route.via_phone);
            let config = route.agent.config();
            assert!(config.proxy().is_none());
            assert_eq!(config.max_redirects(), 0);
            assert_eq!(config.timeouts().connect, Some(Duration::from_secs(3)));
            assert_eq!(config.timeouts().global, None);
            assert_eq!(config.timeouts().send_body, None);
            assert_eq!(config.timeouts().recv_body, None);
        }
    }

    #[test]
    fn manual_307_rewinds_the_file_and_strips_cross_origin_credentials() {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = url::Url::parse(&format!("http://{}/logs", first.local_addr().unwrap())).unwrap();
        let destination = second.local_addr().unwrap();
        let server = thread::spawn(move || {
            for (listener, initial) in [(first, true), (second, false)] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.starts_with("put /logs http/1.1\r\n"));
                assert!(headers.contains("user-agent: python-requests/2.34.2\r\n"));
                assert_eq!(headers.contains("authorization:"), initial);
                assert_eq!(headers.contains("cookie:"), initial);
                let mut body = [0; 9];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(&body, b"route-log");
                if initial {
                    write!(socket, "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{destination}/logs\r\nContent-Length: 0\r\n\r\n").unwrap();
                } else {
                    socket
                        .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();
                }
            }
        });
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"route-log").unwrap();
        let mut body = Body::File(file);
        let response = transfer()
            .request(
                url,
                ureq::http::Method::PUT,
                BTreeMap::from([
                    ("authorization".to_owned(), "fixture".to_owned()),
                    ("cookie".to_owned(), "test=1".to_owned()),
                ]),
                Some(&mut body),
            )
            .unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(response.length, "9");
        server.join().unwrap();
    }
}
