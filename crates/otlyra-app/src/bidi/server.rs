//! The WebSocket a client speaks the protocol over.
//!
//! One connection at a time, on the thread that owns the browser. A browser
//! cannot be driven from two places at once without inventing an answer to
//! *whose navigation wins*, so a second client waits in the listener's backlog
//! until the first goes away — which is a queue rather than a refusal, and is
//! what a driver that reconnects after a crash needs.
//!
//! Blocking, and on the browser's own thread. The page holds `Rc`s all the way
//! down and is not `Send`; an async runtime around it would buy nothing, cost a
//! second scheduler beside the fetch threads, and put a lock between a command
//! and the state it is about.

use std::net::{SocketAddr, TcpListener};

use serde_json::Value;
use tungstenite::handshake::server::{ErrorResponse, Request};
use tungstenite::http::{StatusCode, header};

use super::{Command, Session, success};

/// A listening endpoint, and the address it ended up on.
pub struct Server {
    listener: TcpListener,
    address: SocketAddr,
    download_directory: Option<crate::downloads::AutomationDirectory>,
}

/// Start listening on `port` of the loopback.
///
/// The loopback and nothing else: this endpoint drives a browser — it navigates,
/// it clicks, it reads what is on screen — and a port that answered the network
/// would be handing that to whoever asked. A client on another machine belongs
/// behind an explicit tunnel the person set up, not behind a default.
///
/// Port `0` asks the system for a free one, which is what a test wants and what
/// a driver that reads the address back can use.
pub fn listen(port: u16) -> std::io::Result<Server> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))?;
    let address = listener.local_addr()?;
    Ok(Server {
        listener,
        address,
        download_directory: crate::downloads::AutomationDirectory::from_environment(),
    })
}

impl Server {
    /// Where clients connect.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The address as a client writes it.
    pub fn url(&self) -> String {
        format!("ws://{}/session", self.address)
    }

    /// Accept one client and answer it until it goes away.
    ///
    /// Returns when the client disconnects, so a caller that wants to serve
    /// another calls again, unless the driver explicitly sends `browser.close`.
    pub fn serve_one(&self, session: &mut Session) -> std::io::Result<()> {
        let (stream, peer) = self.listener.accept()?;
        tracing::info!(%peer, "a driver connected");
        // A read that gives up after a moment, so a client that subscribes and
        // then waits still hears about things. Without it the loop would sit in
        // `read` until the client said something, and an event would only ever
        // arrive behind the next command — which is not an event, it is an
        // answer with a delay.
        stream.set_read_timeout(Some(POLL))?;
        let mut socket = match tungstenite::accept_hdr(stream, |request: &Request, response| {
            if let Some(status) = refused_upgrade(request) {
                let mut error = ErrorResponse::new(None);
                *error.status_mut() = status;
                Err(error)
            } else {
                Ok(response)
            }
        }) {
            Ok(socket) => socket,
            Err(error) => {
                tracing::warn!(%error, "a WebSocket upgrade was rejected");
                return Ok(());
            }
        };

        session.attach_download_protocol(self.download_directory.clone());

        loop {
            let message = match socket.read() {
                Ok(message) => Some(message),
                // Nothing was said in time, which is not a failure: it is the
                // gap events are delivered in.
                Err(tungstenite::Error::Io(error)) if would_block(&error) => None,
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "the connection failed");
                    break;
                }
            };

            if let Some(message) = message {
                let text = match message {
                    tungstenite::Message::Text(text) => text.to_string(),
                    tungstenite::Message::Close(_) => break,
                    // Ping and pong are answered by tungstenite itself; a binary
                    // frame is not something this protocol ever sends.
                    _ => continue,
                };

                // `None` for a command that was started and cannot be answered
                // yet. Its reply comes out of `resolve` below, on whichever turn
                // of this loop the browser gets far enough — which is the whole
                // reason a driver can send a second command while the first is
                // still loading.
                if let Some(reply) = start(session, &text)
                    && !send(&mut socket, &reply)
                {
                    break;
                }
                if session.close_requested() {
                    break;
                }
            }

            // Take in whatever the fetch threads finished, so a parked command
            // has something new to be measured against and the events below have
            // something to report.
            session.pump();

            let mut failed = false;
            for (id, answer) in session.resolve() {
                let reply = match answer {
                    Ok(result) => success(id, result),
                    Err(error) => error.to_message(Some(id)),
                };
                if !send(&mut socket, &reply) {
                    failed = true;
                    break;
                }
            }

            // After the answers, so a command that causes an event — a navigation
            // causes several — is answered before the events it caused arrive.
            if !failed {
                for event in session.drain_events() {
                    if !send(&mut socket, &event) {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                break;
            }
        }

        // Whatever this client set up goes with it. Above all its intercepts: the
        // gate lives on the browser and would otherwise stay installed with
        // nobody left to answer it, so every address it matches would be held
        // forever — including for the client that connects next.
        session.disconnected();
        if session.close_requested() {
            session.browser.finish_bidi_downloads();
        }
        tracing::info!(%peer, "the driver went away");
        Ok(())
    }
}

/// Loopback is a transport restriction, not permission for web pages. Only
/// native driver clients without an Origin header may use this endpoint.
fn refused_upgrade(request: &Request) -> Option<StatusCode> {
    if request.headers().contains_key(header::ORIGIN) {
        Some(StatusCode::FORBIDDEN)
    } else if request.uri().path_and_query().map(|target| target.as_str()) != Some("/session") {
        Some(StatusCode::NOT_FOUND)
    } else {
        None
    }
}

/// How long a read waits before the loop goes round to deliver events.
///
/// Short enough that an event is not noticeably late, long enough that an idle
/// connection is not a spin. A driver watching a page load is watching something
/// that takes tens of milliseconds a step.
const POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Whether an IO error is *nothing happened yet* rather than a failure.
///
/// A timed-out read is spelled differently on different systems, and both mean
/// the same thing here.
fn would_block(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Send one message, saying whether the connection survived it.
fn send(socket: &mut tungstenite::WebSocket<std::net::TcpStream>, message: &Value) -> bool {
    socket
        .send(tungstenite::Message::Text(message.to_string().into()))
        .is_ok()
}

/// Start one message, and hand back a reply if there is one yet.
///
/// `None` means the command was started and parked — its reply will come out of
/// [`Session::resolve`] under the same id. Apart from the socket so it can be
/// tested without one: what a protocol gets wrong is almost never the framing.
pub(super) fn start(session: &mut Session, text: &str) -> Option<Value> {
    let command = match Command::parse(text) {
        Ok(command) => command,
        // A message with no id cannot be answered with an error carrying its id,
        // because it has none. The specification says to send one anyway.
        Err(error) => return Some(error.to_message(None)),
    };
    match session.begin(&command) {
        Ok(super::Outcome::Done(result)) => Some(success(command.id, result)),
        Ok(super::Outcome::Parked) => None,
        Err(error) => Some(error.to_message(Some(command.id))),
    }
}

/// The same, waiting for a parked command rather than leaving it.
///
/// What a test uses, and nothing else: the loop above must not wait, and this
/// exists so a case can be written as one message in and one message out.
#[cfg(test)]
pub(super) fn answer(session: &mut Session, text: &str) -> Value {
    let command = match Command::parse(text) {
        Ok(command) => command,
        Err(error) => return error.to_message(None),
    };
    match session.dispatch(&command) {
        Ok(result) => success(command.id, result),
        Err(error) => error.to_message(Some(command.id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bidi::Session;
    use crate::browser::Browser;
    use crate::fetcher::{Loaded, Loader};
    use serde_json::json;

    struct Nothing;

    impl Loader for Nothing {
        fn load(&self, _url: &str) -> Result<Loaded, String> {
            Err("this test fetches nothing".to_owned())
        }
    }

    fn session() -> Session {
        Session::new(Browser::new(Nothing), (400, 300))
    }

    #[test]
    fn a_reply_carries_the_id_it_was_asked_under() {
        let mut session = session();
        let reply = answer(&mut session, r#"{"id":7,"method":"session.status"}"#);
        assert_eq!(reply["type"], json!("success"));
        assert_eq!(reply["id"], json!(7));
    }

    #[test]
    fn a_message_that_is_not_a_command_is_still_answered() {
        let mut session = session();
        // Silence would leave a client waiting on a reply that is never coming,
        // which is worse than an error it can print.
        let reply = answer(&mut session, "{}");
        assert_eq!(reply["type"], json!("error"));
        assert_eq!(reply["id"], Value::Null);
        assert_eq!(reply["error"], json!("invalid argument"));
    }

    #[test]
    fn an_error_is_answered_under_the_id_that_caused_it() {
        let mut session = session();
        let reply = answer(&mut session, r#"{"id":3,"method":"nope.nothing"}"#);
        assert_eq!(reply["type"], json!("error"));
        assert_eq!(reply["id"], json!(3));
        assert_eq!(reply["error"], json!("unknown command"));
    }

    #[test]
    fn port_zero_asks_the_system_for_one_and_says_which() {
        let server = listen(0).expect("the loopback is bindable");
        assert!(server.address().port() > 0);
        assert!(server.url().starts_with("ws://127.0.0.1:"));
        // The loopback and nothing else: this endpoint drives a browser.
        assert!(server.address().ip().is_loopback());
    }

    #[test]
    fn only_a_native_client_at_the_session_endpoint_can_upgrade() {
        let native = Request::builder().uri("/session").body(()).unwrap();
        assert_eq!(refused_upgrade(&native), None);
        for origin in ["https://fixture.test", "http://127.0.0.1:8080", "null", ""] {
            let browser = Request::builder()
                .uri("/session")
                .header(header::ORIGIN, origin)
                .body(())
                .unwrap();
            assert_eq!(refused_upgrade(&browser), Some(StatusCode::FORBIDDEN));
        }
        for path in ["/", "/session?anything", "/session/other"] {
            let unknown = Request::builder().uri(path).body(()).unwrap();
            assert_eq!(refused_upgrade(&unknown), Some(StatusCode::NOT_FOUND));
        }
    }
}
