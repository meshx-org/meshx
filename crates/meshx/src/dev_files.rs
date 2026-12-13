//! What `meshx dev` serves besides workloads: the `served-image`,
//! `served-files` and `served-content` artifacts of a render, on a listener
//! of their own. A shell loads an app's components and files from here.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::Context as _;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use tracing::{debug, warn};

/// One thing served at a URL path.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Served {
    /// Fixed content.
    Content {
        media_type: String,
        content: Arc<Vec<u8>>,
    },
    /// A file, read on each request so a rebuild is served at once.
    File { path: PathBuf, media_type: String },
    /// A directory's files under a path ending in `/`.
    Dir(PathBuf),
}

/// The paths served, replaced as a whole on each render.
#[derive(Clone, Default)]
pub(crate) struct Files {
    served: Arc<RwLock<BTreeMap<String, Served>>>,
}

impl Files {
    pub(crate) fn set(&self, served: BTreeMap<String, Served>) {
        *self.served.write().unwrap_or_else(PoisonError::into_inner) = served;
    }

    /// What serves `path`: an exact entry, or the longest directory entry
    /// it is under, with the rest of the path.
    fn lookup(&self, path: &str) -> Option<(Served, String)> {
        let served = self.served.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = served.get(path) {
            return Some((found.clone(), String::new()));
        }
        served
            .iter()
            .filter(|(at, s)| matches!(s, Served::Dir(_)) && path.starts_with(at.as_str()))
            .max_by_key(|(at, _)| at.len())
            .map(|(at, s)| (s.clone(), path[at.len()..].to_string()))
    }

    /// Serve on `address` until the process ends.
    pub(crate) async fn listen(&self, address: SocketAddr) -> anyhow::Result<SocketAddr> {
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .with_context(|| format!("failed to listen on {address} for served files"))?;
        let bound = listener.local_addr()?;
        let files = self.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        warn!("files server: accept failed: {e}");
                        continue;
                    }
                };
                let files = files.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let files = files.clone();
                        async move { Ok::<_, Infallible>(files.respond(req).await) }
                    });
                    if let Err(e) = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await
                    {
                        debug!("files server: connection ended: {e}");
                    }
                });
            }
        });
        Ok(bound)
    }

    async fn respond(&self, req: Request<Incoming>) -> Response<Full<Bytes>> {
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let path = req.uri().path();
        let Some((served, rest)) = self.lookup(path) else {
            return status(StatusCode::NOT_FOUND);
        };
        let (content, media_type) = match served {
            Served::Content {
                media_type,
                content,
            } => (content.as_ref().clone(), media_type),
            Served::File { path, media_type } => match tokio::fs::read(&path).await {
                Ok(content) => (content, media_type),
                Err(e) => {
                    warn!(path = %path.display(), "files server: {e}");
                    return status(StatusCode::NOT_FOUND);
                }
            },
            Served::Dir(dir) => {
                let Some(path) = within(&dir, &rest) else {
                    return status(StatusCode::NOT_FOUND);
                };
                match tokio::fs::read(&path).await {
                    Ok(content) => (content, media_type_of(&path).to_string()),
                    Err(_) => return status(StatusCode::NOT_FOUND),
                }
            }
        };
        let body = if req.method() == Method::HEAD {
            Bytes::new()
        } else {
            Bytes::from(content)
        };
        Response::builder()
            .header(header::CONTENT_TYPE, media_type)
            // A shell served from another origin reads these.
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Full::new(body))
            .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
    }
}

fn status(code: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = code;
    response
}

/// `rest` under `dir`, if it names a file there: no `..`, no absolute path,
/// and nothing that leaves `dir` through a link.
fn within(dir: &Path, rest: &str) -> Option<PathBuf> {
    let rest = Path::new(rest);
    if rest.as_os_str().is_empty() || !rest.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let path = dir.join(rest).canonicalize().ok()?;
    let dir = dir.canonicalize().ok()?;
    (path.starts_with(&dir) && path.is_file()).then_some(path)
}

fn media_type_of(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_to_exact_entries_then_the_longest_directory() {
        let files = Files::default();
        let content = Served::Content {
            media_type: "application/json".into(),
            content: Arc::new(b"{}".to_vec()),
        };
        files.set(BTreeMap::from([
            ("/apps/shop/notes.json".into(), content.clone()),
            ("/apps/shop/files/".into(), Served::Dir("/a".into())),
            ("/apps/shop/files/icons/".into(), Served::Dir("/b".into())),
        ]));
        assert_eq!(
            files.lookup("/apps/shop/notes.json"),
            Some((content, String::new()))
        );
        assert_eq!(
            files.lookup("/apps/shop/files/icons/mail.svg"),
            Some((Served::Dir("/b".into()), "mail.svg".into()))
        );
        assert_eq!(
            files.lookup("/apps/shop/files/index.html"),
            Some((Served::Dir("/a".into()), "index.html".into()))
        );
        assert_eq!(files.lookup("/apps/other.json"), None);
    }

    #[test]
    fn a_directory_serves_only_files_inside_it() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("assets");
        std::fs::create_dir_all(dir.join("icons")).unwrap();
        std::fs::write(dir.join("icons/a.svg"), "<svg/>").unwrap();
        std::fs::write(root.path().join("secret"), "no").unwrap();
        assert!(within(&dir, "icons/a.svg").is_some());
        assert!(within(&dir, "../secret").is_none());
        assert!(within(&dir, "/etc/passwd").is_none());
        assert!(within(&dir, "icons").is_none(), "a directory isn't a file");
        assert!(within(&dir, "").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.path().join("secret"), dir.join("link")).unwrap();
            assert!(
                within(&dir, "link").is_none(),
                "a link out of the directory"
            );
        }
    }

    #[tokio::test]
    async fn serves_over_http_with_cors() {
        let files = Files::default();
        files.set(BTreeMap::from([(
            "/apps/shop/notes.json".into(),
            Served::Content {
                media_type: "application/json".into(),
                content: Arc::new(br#"{"label":"Shop"}"#.to_vec()),
            },
        )]));
        let address = files.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        let get = |path: &str| {
            Request::get(path)
                .header(header::HOST, "localhost")
                .body(http_body_util::Empty::<Bytes>::new())
                .unwrap()
        };
        let response = sender
            .send_request(get("/apps/shop/notes.json"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        use http_body_util::BodyExt as _;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], br#"{"label":"Shop"}"#);
        let missing = sender.send_request(get("/nope")).await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
