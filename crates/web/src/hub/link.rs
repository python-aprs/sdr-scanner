//! The connection between a site and the hub.
//!
//! The site opens it, as a WebSocket, since only the hub has a public
//! address (and proxies such as Cloudflare pass WebSockets on). Inside runs
//! `yamux`, which carries any number of streams, and each stream is one
//! HTTP/1.1 exchange in the other direction: the hub is the client, the
//! site's own web interface the server. So the hub can ask a site for
//! anything a browser there could, live WebSockets included.

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use hyper_util::rt::TokioIo;
use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

/// A site with nothing to say for this long says that it is there, which
/// the hub answers. Mobile networks forget a quiet connection after a minute
/// or more, and Cloudflare after 100 s.
const PING: Duration = Duration::from_secs(45);
/// With nothing heard for this long the connection is dead.
const SILENCE: Duration = Duration::from_secs(100);
/// Wait this long for more to send along: a packet costs some 70 bytes on
/// a data plan before there is anything in it.
const GATHER: Duration = Duration::from_millis(3);
/// The longest a site may take to start answering. More than its longest
/// wait for something new ([`super::site::WAIT`]).
const ANSWER: Duration = Duration::from_secs(80);

/// A WebSocket message, as the server's library (axum) and the client's
/// (tungstenite) have it.
pub trait Frame: Send + 'static {
    fn data(b: Vec<u8>) -> Self;
    fn ping() -> Self;
    /// What it carries, if it isn't a control message.
    fn into_data(self) -> Option<Vec<u8>>;
}

impl Frame for axum::extract::ws::Message {
    fn data(b: Vec<u8>) -> Self {
        Self::Binary(b.into())
    }
    fn ping() -> Self {
        Self::Ping(Default::default())
    }
    fn into_data(self) -> Option<Vec<u8>> {
        match self {
            Self::Binary(b) => Some(b.into()),
            _ => None,
        }
    }
}

impl Frame for tokio_tungstenite::tungstenite::Message {
    fn data(b: Vec<u8>) -> Self {
        Self::Binary(b.into())
    }
    fn ping() -> Self {
        Self::Ping(Default::default())
    }
    fn into_data(self) -> Option<Vec<u8>> {
        match self {
            Self::Binary(b) => Some(b.into()),
            _ => None,
        }
    }
}

/// Carry bytes between `pipe` and the WebSocket until either ends.
async fn pump<S, M, E>(ws: S, pipe: DuplexStream, pings: bool)
where
    S: Stream<Item = Result<M, E>> + Sink<M> + Send,
    M: Frame,
{
    let (mut tx, mut rx) = ws.split();
    let (mut from, mut to) = tokio::io::split(pipe);
    let out = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let m = match tokio::time::timeout(PING, from.read(&mut buf)).await {
                Ok(Ok(mut n)) if n > 0 => {
                    while n < buf.len()
                        && let Ok(Ok(more)) =
                            tokio::time::timeout(GATHER, from.read(&mut buf[n..])).await
                        && more > 0
                    {
                        n += more;
                    }
                    M::data(buf[..n].to_vec())
                }
                Ok(_) => break,
                Err(_) if pings => M::ping(),
                Err(_) => continue,
            };
            if tx.send(m).await.is_err() {
                break;
            }
        }
    };
    let back = async {
        while let Ok(Some(Ok(m))) = tokio::time::timeout(SILENCE, rx.next()).await {
            if let Some(d) = m.into_data()
                && to.write_all(&d).await.is_err()
            {
                break;
            }
        }
    };
    tokio::select! {
        () = out => {}
        () = back => {}
    }
}

type Mux = yamux::Connection<tokio_util::compat::Compat<DuplexStream>>;

fn mux(pipe: DuplexStream, mode: yamux::Mode) -> Mux {
    yamux::Connection::new(pipe.compat(), yamux::Config::default(), mode)
}

/// The site's end: answer the hub's requests with `app` until the
/// connection ends.
pub async fn serve<S, M, E>(ws: S, app: axum::Router)
where
    S: Stream<Item = Result<M, E>> + Sink<M> + Send,
    M: Frame,
{
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let mut mux = mux(ours, yamux::Mode::Server);
    let answer = async {
        while let Some(Ok(stream)) = poll_fn(|cx| mux.poll_next_inbound(cx)).await {
            let app = hyper_util::service::TowerToHyperService::new(app.clone());
            tokio::spawn(async move {
                // An error is a hub that went away half way.
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream.compat()), app)
                    .with_upgrades()
                    .await;
            });
        }
    };
    tokio::select! {
        () = answer => {}
        () = pump(ws, theirs, true) => {}
    }
}

/// The hub's end: something to send requests with.
#[derive(Clone)]
pub struct Link {
    open: mpsc::Sender<oneshot::Sender<yamux::Stream>>,
}

impl Link {
    /// A link, and what keeps it going: run it until it ends.
    pub fn new<S, M, E>(ws: S) -> (Link, impl Future<Output = ()>)
    where
        S: Stream<Item = Result<M, E>> + Sink<M> + Send,
        M: Frame,
    {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (open, mut asked) = mpsc::channel::<oneshot::Sender<yamux::Stream>>(16);
        let mut mux = mux(ours, yamux::Mode::Client);
        let mut waiting: Option<oneshot::Sender<yamux::Stream>> = None;
        let streams = poll_fn(move |cx| {
            loop {
                if waiting.is_none()
                    && let Poll::Ready(w) = asked.poll_recv(cx)
                {
                    match w {
                        Some(w) => waiting = Some(w),
                        None => return Poll::Ready(()),
                    }
                }
                if waiting.is_some()
                    && let Poll::Ready(s) = mux.poll_new_outbound(cx)
                {
                    let (Ok(s), Some(w)) = (s, waiting.take()) else {
                        return Poll::Ready(());
                    };
                    let _ = w.send(s);
                    continue;
                }
                // This also moves the bytes of the open streams.
                match mux.poll_next_inbound(cx) {
                    // Sites have nothing to ask.
                    Poll::Ready(Some(Ok(_))) => {}
                    Poll::Ready(_) => return Poll::Ready(()),
                    Poll::Pending => return Poll::Pending,
                }
            }
        });
        let run = async move {
            tokio::select! {
                () = streams => {}
                () = pump(ws, theirs, false) => {}
            }
        };
        (Link { open }, run)
    }

    /// Whether it is still there.
    pub fn up(&self) -> bool {
        !self.open.is_closed()
    }

    /// Send a request to the site. For an upgrade (a WebSocket), the
    /// response has the site's end of it.
    pub async fn request(&self, req: Request) -> Result<Response, String> {
        let lost = |_| "the connection to the site was lost".to_string();
        let ask = async {
            let (tx, rx) = oneshot::channel();
            self.open.send(tx).await.map_err(|_| lost(()))?;
            let stream = rx.await.map_err(|_| lost(()))?;
            let (mut send, conn) =
                hyper::client::conn::http1::handshake::<_, Body>(TokioIo::new(stream.compat()))
                    .await
                    .map_err(|_| lost(()))?;
            tokio::spawn(conn.with_upgrades());
            send.send_request(req).await.map_err(|_| lost(()))
        };
        match tokio::time::timeout(ANSWER, ask).await {
            Ok(r) => r.map(|r| r.map(Body::new)),
            Err(_) => Err("the site didn't answer in time".into()),
        }
    }
}
