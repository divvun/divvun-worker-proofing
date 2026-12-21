//! The HTTP server, in place of poem's own.
//!
//! poem's goes on with a request whose client has left: once hyper has ended
//! the connection, poem 3.1.12 polls it to the end all the same. A client that
//! gives up on a long text would leave it being checked for as long as it
//! takes, and one that then tries again would start another.

use std::{future::Future, pin::pin, sync::Arc, time::Duration};

use hyper::{body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::{conn::auto, graceful::GracefulShutdown},
};
use poem::{
    Endpoint, Request,
    http::uri::Scheme,
    web::{LocalAddr, RemoteAddr},
};
use tokio::{net::TcpListener, task::JoinSet};

/// Serves `app` until `shutdown` ends, and then lets the requests in progress
/// go on for up to `timeout`, dropping any still left. A request whose client
/// leaves is dropped too.
pub async fn serve(
    listener: TcpListener,
    app: impl Endpoint + 'static,
    shutdown: impl Future<Output = ()>,
    timeout: Duration,
) -> std::io::Result<()> {
    let app = Arc::new(app);
    let local = LocalAddr(listener.local_addr()?.into());
    tracing::info!("Listening on {local}");

    let connections = GracefulShutdown::new();
    let mut tasks = JoinSet::new();
    let mut shutdown = pin!(shutdown);
    loop {
        let (socket, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(e) => {
                    // Such as too many open files, which would fail again at
                    // once.
                    tracing::warn!("Could not accept a connection: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            Some(_) = tasks.join_next() => continue,
            _ = &mut shutdown => break,
        };

        let app = Arc::clone(&app);
        let (local, remote) = (local.clone(), RemoteAddr(peer.into()));
        let service = service_fn(move |request: hyper::Request<Incoming>| {
            let app = Arc::clone(&app);
            let request = Request::from((request, local.clone(), remote.clone(), Scheme::HTTP));
            async move {
                Ok::<hyper::Response<_>, std::convert::Infallible>(
                    app.get_response(request).await.into(),
                )
            }
        });
        let builder = auto::Builder::new(TokioExecutor::new());
        let connection = builder.serve_connection(TokioIo::new(socket), service);
        let connection = connections.watch(connection.into_owned());
        tasks.spawn(async move {
            if let Err(e) = connection.await {
                tracing::debug!("A connection ended early: {e}");
            }
        });
    }

    drop(listener);
    tokio::select! {
        _ = connections.shutdown() => {}
        _ = tokio::time::sleep(timeout) => {
            tracing::warn!("Dropping the requests still in progress after {timeout:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use poem::{Route, get, handler, http::StatusCode, web::Data};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::mpsc,
    };

    const LIMIT: Duration = Duration::from_secs(10);

    /// Says `started`, and then `dropped` when the request it serves is.
    #[handler]
    async fn forever(Data(events): Data<&mpsc::UnboundedSender<&'static str>>) -> StatusCode {
        struct Dropped(mpsc::UnboundedSender<&'static str>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.send("dropped");
            }
        }
        let _dropped = Dropped(events.clone());
        let _ = events.send("started");
        std::future::pending().await
    }

    #[handler]
    async fn slow(Data(events): Data<&mpsc::UnboundedSender<&'static str>>) -> &'static str {
        let _ = events.send("started");
        tokio::time::sleep(Duration::from_millis(300)).await;
        "done"
    }

    async fn request(address: std::net::SocketAddr, path: &str) -> TcpStream {
        let mut client = TcpStream::connect(address).await.unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
        client.write_all(head.as_bytes()).await.unwrap();
        client
    }

    #[tokio::test]
    async fn a_request_whose_client_leaves_is_dropped() {
        let (events, mut seen) = mpsc::unbounded_channel();
        let app = Route::new().at("/", get(forever));
        let app = poem::EndpointExt::data(app, events);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, app, std::future::pending(), LIMIT));

        let client = request(address, "/").await;
        assert_eq!(seen.recv().await, Some("started"));
        drop(client);
        let next = tokio::time::timeout(LIMIT, seen.recv()).await;
        assert_eq!(next, Ok(Some("dropped")));
    }

    #[tokio::test]
    async fn a_shutdown_drops_a_request_that_outlasts_the_timeout() {
        let (events, mut seen) = mpsc::unbounded_channel();
        let app = Route::new().at("/", get(forever));
        let app = poem::EndpointExt::data(app, events);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let stopped = async move { stopped.await.unwrap() };
        let timeout = Duration::from_millis(100);
        let server = tokio::spawn(serve(listener, app, stopped, timeout));

        let _client = request(address, "/").await;
        assert_eq!(seen.recv().await, Some("started"));
        stop.send(()).unwrap();
        let next = tokio::time::timeout(LIMIT, seen.recv()).await;
        assert_eq!(next, Ok(Some("dropped")));
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_shutdown_lets_a_request_in_progress_finish() {
        let (events, mut seen) = mpsc::unbounded_channel();
        let app = Route::new().at("/", get(slow));
        let app = poem::EndpointExt::data(app, events);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let stopped = async move { stopped.await.unwrap() };
        let server = tokio::spawn(serve(listener, app, stopped, LIMIT));

        let mut client = request(address, "/").await;
        assert_eq!(seen.recv().await, Some("started"));
        stop.send(()).unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        assert!(answer.ends_with("done"), "{answer}");
        server.await.unwrap().unwrap();
        assert!(TcpStream::connect(address).await.is_err());
    }
}
