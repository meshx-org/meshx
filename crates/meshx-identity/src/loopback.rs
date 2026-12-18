//! Where the browser comes back to on Linux and Windows (RFC 8252 §7.3): a
//! port on 127.0.0.1 that takes one GET of its path, answers with a page
//! saying to go back to MeshX, and hands the URL on (the C++ shell's
//! `platform/loopback_redirect.{h,cc}`).

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::channel::oneshot;

/// A listening port, until it's answered or dropped (which lets the port go).
pub struct LoopbackRedirect {
    uri: String,
    stop: Arc<AtomicBool>,
    answer: Option<oneshot::Receiver<String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackRedirect {
    /// A port of the system's pick (§7.3: any), on 127.0.0.1 only: nothing off
    /// the machine reaches it. `path`, the redirect's (`/oauth`).
    pub fn listen(path: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let uri = format!("http://127.0.0.1:{port}{path}");
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = oneshot::channel();
        let thread = {
            let (uri, path, stop) = (uri.clone(), path.to_string(), stop.clone());
            std::thread::Builder::new()
                .name("meshx-sign-in-redirect".into())
                .spawn(move || serve(listener, &uri, &path, &stop, sender))?
        };
        Ok(Self {
            uri,
            stop,
            answer: Some(receiver),
            thread: Some(thread),
        })
    }

    /// The redirect URI to send: `http://127.0.0.1:<port><path>`.
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// The URL the browser came back to (its query the provider's answer);
    /// none once it's dropped, or asked twice. The future owns what it waits
    /// on, so the listener can be held (or dropped, to stop) elsewhere.
    pub fn answer(&mut self) -> impl std::future::Future<Output = Option<String>> + Send + 'static {
        let answer = self.answer.take();
        async move { answer?.await.ok() }
    }
}

impl Drop for LoopbackRedirect {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(listener: TcpListener, uri: &str, path: &str, stop: &AtomicBool, done: oneshot::Sender<String>) {
    while !stop.load(Ordering::Relaxed) {
        let mut client = match listener.accept() {
            Ok((client, _)) => client,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100)); // (a turn to look at stop)
                continue;
            }
            Err(_) => continue,
        };
        let request = read_head(&mut client, stop);
        let (url, reply) = answer(&request, uri, path);
        let _ = client.write_all(reply.as_bytes());
        drop(client);
        if let Some(url) = url {
            let _ = done.send(url);
            return; // (once: the port's let go with the listener)
        }
    }
}

/// Its request's head: a few KiB at most, within a few seconds.
fn read_head(client: &mut TcpStream, stop: &AtomicBool) -> String {
    let _ = client.set_nonblocking(false);
    let _ = client.set_read_timeout(Some(Duration::from_millis(200)));
    let give_up = Instant::now() + Duration::from_secs(5);
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    while !request.windows(4).any(|w| w == b"\r\n\r\n")
        && request.len() < 16384
        && !stop.load(Ordering::Relaxed)
        && Instant::now() < give_up
    {
        match client.read(&mut chunk) {
            Ok(0) => break,
            Ok(got) => request.extend_from_slice(&chunk[..got]),
            Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

/// What `request` gets: only a GET whose target is `path` exactly, then a
/// query (the provider's answer) or nothing, is the answer, as `uri` and
/// its query. Anything else, a 404.
pub fn answer(request: &str, uri: &str, path: &str) -> (Option<String>, String) {
    let line = request.split("\r\n").next().unwrap_or("");
    let target = line.strip_prefix("GET ").and_then(|rest| rest.split(' ').next()).unwrap_or("");
    let Some(query) = target.strip_prefix(path).filter(|query| query.is_empty() || query.starts_with('?')) else {
        return (None, response("404 Not Found", &page("Not here", "This address only takes MeshX's sign-in.")));
    };
    let refused = query.contains("?error=") || query.contains("&error=");
    let title = if refused { "Signing in didn't finish" } else { "Back to MeshX" };
    let reply = response("200 OK", &page(title, "You can close this tab and go back to MeshX."));
    (Some(format!("{uri}{query}")), reply)
}

/// What the browser's tab shows: plain, the system's own font, light or dark.
fn page(title: &str, line: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\">\
         <meta name=\"color-scheme\" content=\"light dark\"><title>{title}</title>\
         <style>body{{font:16px/1.5 system-ui,sans-serif;display:grid;place-items:center;\
         min-height:90vh;margin:0}}main{{max-width:24rem;padding:0 1.5rem}}h1{{font-size:1.5rem;margin:0 0 .5rem}}\
         p{{margin:0;opacity:.7}}</style></head><body><main><h1>{title}</h1><p>{line}</p></main></body></html>"
    )
}

fn response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_path_is_the_answer() {
        let uri = "http://127.0.0.1:5000/oauth";
        let (url, reply) = answer("GET /oauth?code=1&state=s HTTP/1.1\r\nHost: x\r\n\r\n", uri, "/oauth");
        assert_eq!(url.as_deref(), Some("http://127.0.0.1:5000/oauth?code=1&state=s"));
        assert!(reply.starts_with("HTTP/1.1 200") && reply.contains("Back to MeshX"));
        let (_, reply) = answer("GET /oauth?error=access_denied HTTP/1.1\r\n\r\n", uri, "/oauth");
        assert!(reply.contains("didn't finish"));
        for request in ["GET /oauthx?code=1 HTTP/1.1\r\n\r\n", "POST /oauth?code=1 HTTP/1.1\r\n\r\n", "GET /favicon.ico HTTP/1.1\r\n\r\n", ""] {
            let (url, reply) = answer(request, uri, "/oauth");
            assert!(url.is_none() && reply.starts_with("HTTP/1.1 404"), "{request}");
        }
    }

    #[tokio::test]
    async fn a_browser_comes_back() {
        let mut redirect = LoopbackRedirect::listen("/oauth").unwrap();
        let address = redirect.uri().trim_start_matches("http://").trim_end_matches("/oauth").to_string();
        let ask = move |target: &'static str| {
            let address = address.clone();
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(address).unwrap();
                write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).unwrap();
                reply
            })
            .join()
            .unwrap()
        };
        assert!(ask("/favicon.ico").starts_with("HTTP/1.1 404"));
        assert!(ask("/oauth?code=c&state=s").starts_with("HTTP/1.1 200"));
        let url = redirect.answer().await.unwrap();
        assert!(url.ends_with("/oauth?code=c&state=s"), "{url}");
    }
}
